import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/sdp_sections.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_jsep.dart';
import 'helpers/old_peer.dart';
import 'helpers/vc_pair.dart';

/// HOL-SEC-274. Every media section of an applied offer is a transceiver for
/// the leg's life (about 1 MB each on desktop), so a description past the cap
/// never reaches a peer connection. The node refuses it first
/// (`node::sdp_gate`); this is the Dart mirror, and what a voice leg does
/// instead: rebuild, spaced out, so a 0.14.x peer that grew a section per mic
/// re-capture keeps its voice and a hostile one cannot loop us.

String offerWith(int live, {int rejected = 0}) {
  final b = StringBuffer('v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n');
  for (var i = 0; i < live; i++) {
    b.write('m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:$i\r\na=sendrecv\r\n');
  }
  for (var i = 0; i < rejected; i++) {
    b.write('m=audio 0 UDP/TLS/RTP/SAVPF 111\r\na=mid:r$i\r\na=inactive\r\n');
  }
  return b.toString();
}

late WireApi wire;

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  wire = WireApi();
  setUpAll(() => RustLib.initMock(api: wire));

  group('the section count', () {
    test('counts every section and the live ones, as the node does', () {
      expect(sdpSectionCounts(offerWith(3, rejected: 2)), (total: 5, live: 3));
      expect(
          sdpSectionCounts('v=0\nm=audio 9/2 RTP/AVP 0\nm=video 0 RTP/AVP 96\n'
              'a=bundle-only\nm=video 0 RTP/AVP 96\n'),
          (total: 3, live: 2));
      expect(sdpSectionCounts('v=0\r\na=x m=audio 9 RTP/AVP 0\r\n'),
          (total: 0, live: 0));
    });

    test('counts what libwebrtc counts, on the vectors the node reads too', () {
      final doc = jsonDecode(
          File('test/sdp_section_vectors.json').readAsStringSync()) as Map;
      final vectors = doc['vectors'] as List;
      expect(vectors.length, greaterThanOrEqualTo(10));
      for (final v in vectors) {
        expect(sdpSectionCounts(v['sdp'] as String),
            (total: v['total'] as int, live: v['live'] as int),
            reason: '${v['name']}');
      }
    });

    // Reviewer round 2: libwebrtc's HasAttribute matches "bundle-only" when
    // the next char is end of line, ':' or ' ', and a bundle-only section on
    // port 0 is not rejected.
    test('a bundle-only section libwebrtc reads as live counts as live', () {
      String sections(String marker, int n) {
        final b = StringBuffer('v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n');
        b.write('a=group:BUNDLE ${List.generate(n, (i) => '$i').join(' ')}\r\n');
        for (var i = 0; i < n; i++) {
          b.write('m=audio ${i == 0 ? 9 : 0} UDP/TLS/RTP/SAVPF 111\r\n'
              'a=mid:$i\r\n$marker\r\na=sendrecv\r\n');
        }
        return b.toString();
      }

      const n = maxSdpMediaSections;
      for (final marker in [
        'a=bundle-only:1',
        'a=bundle-only x',
        'a=bundle-only ',
        'a=bundle-only',
      ]) {
        final sdp = sections(marker, n);
        expect(sdpSectionCounts(sdp).live, n, reason: '"$marker"');
        expect(sdpOverSectionCap(sdp), isTrue, reason: '"$marker"');
        expect(sdpSendingMids(sdp).length, n, reason: '"$marker"');
      }
    });

    test('the cap sits exactly at the node\'s two numbers', () {
      expect(sdpOverSectionCap(offerWith(maxSdpLiveSections)), isFalse);
      expect(sdpOverSectionCap(offerWith(maxSdpLiveSections + 1)), isTrue);
      expect(
          sdpOverSectionCap(offerWith(maxSdpLiveSections,
              rejected: maxSdpMediaSections - maxSdpLiveSections)),
          isFalse);
      expect(sdpOverSectionCap(offerWith(1, rejected: maxSdpMediaSections)),
          isTrue);
      expect(() => checkSdpSections(offerWith(maxSdpLiveSections + 1)),
          throwsA(isA<SdpSectionCapExceeded>()));
    });

    test('names the mids a description sends on', () {
      const sdp = 'v=0\r\n'
          'm=audio 9 X 0\r\na=mid:a\r\na=sendrecv\r\n'
          'm=audio 9 X 0\r\na=mid:b\r\na=recvonly\r\n'
          'm=audio 0 X 0\r\na=mid:c\r\na=sendrecv\r\n'
          'm=audio 9 X 0\r\na=mid:d\r\n'
          'm=audio 9 X 0\r\na=mid:e\r\na=sendonly\r\n'
          'm=audio 9 X 0\r\na=mid:f\r\na=inactive\r\n'
          'm=audio 9 X 0\r\na=mid:g\r\na=recvonly x\r\n'
          'm=audio 9 X 0\r\na=mid:h\r\na=inactivex\r\n';
      expect(sdpSendingMids(sdp), {'a', 'd', 'e', 'h'});
    });
  });

  group('rebuild spacing', () {
    test('runs the first at once, then waits twice as long each time', () {
      var now = DateTime(2026, 11, 29);
      final b = RebuildBackoff(clock: () => now);
      expect(b.admit('p'), Duration.zero);
      expect(b.admit('p'), const Duration(seconds: 30));
      now = now.add(const Duration(seconds: 30));
      expect(b.admit('p'), Duration.zero);
      now = now.add(const Duration(seconds: 59));
      expect(b.admit('p'), const Duration(seconds: 1));
      now = now.add(const Duration(seconds: 1));
      expect(b.admit('p'), Duration.zero);
      for (var i = 0; i < 6; i++) {
        now = now.add(const Duration(minutes: 5));
        expect(b.admit('p'), Duration.zero);
      }
      expect(b.admit('p'), const Duration(minutes: 5), reason: 'capped');
      expect(b.admit('q'), Duration.zero, reason: 'per peer');
      now = now.add(const Duration(minutes: 10));
      expect(b.admit('p'), Duration.zero);
      expect(b.admit('p'), const Duration(seconds: 30),
          reason: 'a quiet stretch starts over');
    });
  });

  group('a voice leg', () {
    late VoiceChannelService a;
    final built = <FakeJsepPc>[];

    setUp(() async {
      mockNativeMic();
      wire.queue.clear();
      wire.sent.clear();
      built.clear();
      a = newMember('a', built);
      await a.startAudio('srv', 'vc');
    });

    tearDown(() async => a.closeAll());

    int offersFromA() =>
        wire.sent.where((m) => m.from == 'a' && m.type == 'sdp_offer').length;

    Future<FakeJsepPc> legWithOldPeer(OldPeer z) async {
      wire.fromOf = (to) => 'a';
      if ('a'.compareTo(z.id) < 0) {
        await a.connectToPeer(z.id);
      } else {
        await z.dial('a');
      }
      await pump(wire, {'a': a, z.id: z});
      final leg = built.lastWhere((p) => p.name.startsWith('a#'));
      expect(z.pc.deliversTo(leg, z.mic.id), isTrue);
      return leg;
    }

    test('an over-cap description is never applied, and the leg is rebuilt',
        () async {
      final z = OldPeer('z', wire, built);
      final leg = await legWithOldPeer(z);
      final applied = leg.remoteApplied;
      final dials = offersFromA();
      for (final type in ['reneg_offer', 'reneg_answer', 'sdp_offer', 'sdp_answer']) {
        await a.handleSignal('z', type,
            jsonEncode({'sdp': offerWith(maxSdpLiveSections + 1)}), 'srv', 'vc');
      }
      await pump(wire, {'a': a, 'z': z});
      expect(leg.remoteApplied, applied,
          reason: 'HOL-SEC-274: an over-cap description reached the connection');
      expect(offersFromA(), dials + 1,
          reason: 'one rebuild (we dial), however many over-cap descriptions came');
      await a.handleSignal('z', 'reneg_offer',
          jsonEncode({'sdp': offerWith(maxSdpLiveSections + 1)}), 'srv', 'vc');
      expect(a.debugRebuildHeldBack('z'), isTrue,
          reason: 'the next one waits out its spacing');
    });

    test('a rebuild under way leaves a forced one unspent, run once it ends',
        () async {
      // Well past one pump of the restart's dial (its own sleeps alone are
      // about 250 ms), so a slow machine still sends the offer inside it.
      VoiceChannelService.legRebuildWindow = const Duration(milliseconds: 1500);
      addTearDown(() =>
          VoiceChannelService.legRebuildWindow = const Duration(seconds: 10));
      final z = OldPeer('z', wire, built);
      await legWithOldPeer(z);
      // z asks for a fresh leg; we dial it, and that rebuild owns the leg.
      await a.handleSignal('z', 'leg_restart', '{}', 'srv', 'vc');
      await pump(wire, {'a': a, 'z': z});
      final dials = offersFromA();
      await a.handleSignal('z', 'reneg_offer',
          jsonEncode({'sdp': offerWith(maxSdpLiveSections + 1)}), 'srv', 'vc');
      expect(a.debugRebuildHeldBack('z'), isTrue,
          reason: 'the rebuild under way refused it, and nothing tries again');
      await Future<void>.delayed(const Duration(milliseconds: 1600));
      await pump(wire, {'a': a, 'z': z});
      expect(offersFromA(), dials + 1, reason: 'it ran once the window ended');
      await a.handleSignal('z', 'reneg_offer',
          jsonEncode({'sdp': offerWith(maxSdpLiveSections + 1)}), 'srv', 'vc');
      await Future<void>.delayed(const Duration(milliseconds: 1600));
      await pump(wire, {'a': a, 'z': z});
      expect(offersFromA(), dials + 1,
          reason: 'the one that ran was the first counted, so the next waits '
              'its 30 s');
    });

    test('the node\'s refusal rebuilds the leg too', () async {
      final z = OldPeer('z', wire, built);
      await legWithOldPeer(z);
      final dials = offersFromA();
      await a.handleSignal('z', 'sdp_over_cap', '{"of":"reneg_offer"}', 'srv', 'vc');
      await pump(wire, {'a': a, 'z': z});
      expect(offersFromA(), dials + 1);
    });

    test('the side that does not dial asks the peer to rebuild', () async {
      final z = OldPeer('0', wire, built);
      await legWithOldPeer(z);
      await a.handleSignal('0', 'reneg_offer',
          jsonEncode({'sdp': offerWith(maxSdpLiveSections + 1)}), 'srv', 'vc');
      await Future<void>.delayed(const Duration(milliseconds: 200));
      expect(wire.sent.where((m) => m.type == 'leg_restart').length, 1);
    });

    for (final dialer in ['us', 'the 0.14.x peer']) {
      test('a 0.14.x peer that grew past the cap keeps its voice ($dialer dial)',
          () async {
        final z = OldPeer(dialer == 'us' ? 'z' : '0', wire, built);
        await legWithOldPeer(z);
        for (var i = 0; i < maxSdpLiveSections + 6; i++) {
          await z.recapture('a');
          await pump(wire, {'a': a, z.id: z});
          final leg = built.lastWhere((p) => p.name.startsWith('a#'));
          expect(z.pc.deliversTo(leg, z.mic.id), isTrue,
              reason: 'its voice after re-capture $i');
          expect(leg.live.length, lessThanOrEqualTo(maxSdpLiveSections),
              reason: 'our leg after re-capture $i');
        }
        expect(built.where((p) => p.name.startsWith('a#')).length, 2,
            reason: 'exactly one rebuild for the whole run');
      });
    }
  });
}
