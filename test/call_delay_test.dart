/// The call delay meter (call audio chain v2, section 7): estimated
/// mouth-to-ear delay = half the round trip + the jitter buffer's wait + the
/// sender's capture chain (ours stands in) + a fixed codec and device
/// allowance, read from the stats the link watchdog already takes.
library;

import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/call_delay_provider.dart';
import 'package:hollow/src/core/services/call_delay.dart';
import 'package:hollow/src/core/services/link_watchdog.dart';
import 'package:hollow/src/ui/call/call_delay_readout.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';

StatsReport _r(String id, String type, Map<String, dynamic> values) =>
    StatsReport(id, type, 0, values);

/// The voice's inbound audio with lifetime jitter buffer sums.
StatsReport _voice({
  required double delayS,
  required num count,
  String id = 'IN-voice',
  String? mid = '0',
}) =>
    _r(id, 'inbound-rtp', {
      'kind': 'audio',
      'mid': ?mid,
      'jitterBufferDelay': delayS,
      'jitterBufferEmittedCount': count,
    });

List<StatsReport> _selectedPair(double rttS, {String id = 'P1'}) => [
      _r('T', 'transport', {'selectedCandidatePairId': id}),
      _r(id, 'candidate-pair',
          {'state': 'succeeded', 'nominated': true, 'currentRoundTripTime': rttS}),
    ];

/// Answers getStats with whatever the test holds right now.
class _StatsPc implements RTCPeerConnection {
  List<StatsReport> stats = const [];

  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async => stats;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

DelayEstimate _est({
  double rtt = 40,
  double? jitter = 30,
  double? chain = 20,
  TargetPlatform platform = TargetPlatform.windows,
}) =>
    estimateDelay(NetworkDelay(rttMs: rtt, jitterMs: jitter),
        chainMs: chain, platform: platform)!;

void main() {
  group('the network half', () {
    test('round trip from the selected pair, not another succeeded one', () {
      final d = NetworkDelaySampler().read([
        _r('P0', 'candidate-pair', {
          'state': 'succeeded',
          'nominated': true,
          'currentRoundTripTime': 0.300,
        }),
        ..._selectedPair(0.042),
      ])!;
      expect(d.rttMs, 42);
      expect(d.jitterMs, isNull, reason: 'no audio played out yet');
    });

    test("the far end's RTCP round trip when the pair has none", () {
      final d = NetworkDelaySampler().read([
        _r('T', 'transport', {'selectedCandidatePairId': 'P1'}),
        _r('P1', 'candidate-pair', {'state': 'succeeded'}),
        _r('RI', 'remote-inbound-rtp', {'kind': 'audio', 'roundTripTime': 0.08}),
      ])!;
      expect(d.rttMs, 80);
    });

    test('nothing readable says nothing', () {
      expect(NetworkDelaySampler().read(const []), isNull);
      expect(
          NetworkDelaySampler().read([
            _r('P1', 'candidate-pair', {'state': 'succeeded'}),
            _r('IN', 'inbound-rtp', {'kind': 'audio'}),
          ]),
          isNull);
    });

    test('the jitter buffer: lifetime average first, then the change per '
        'window', () {
      final s = NetworkDelaySampler();
      // 48000 samples whose waits sum to 2400 s: 50 ms each.
      expect(s.read([_voice(delayS: 2400, count: 48000)])!.jitterMs, 50);
      // The next 48000 add 960 s: 20 ms each, whatever came before.
      expect(s.read([_voice(delayS: 3360, count: 96000)])!.jitterMs, 20);
    });

    test('a window with nothing played out keeps the last figure', () {
      final s = NetworkDelaySampler()..read([_voice(delayS: 2400, count: 48000)]);
      expect(s.read([_voice(delayS: 2400, count: 48000)])!.jitterMs, 50);
    });

    test('a receiver that starts over is read whole, never as a negative '
        'change', () {
      final s = NetworkDelaySampler()..read([_voice(delayS: 9600, count: 96000)]);
      expect(s.read([_voice(delayS: 480, count: 9600)])!.jitterMs, 50);
      final t = NetworkDelaySampler()
        ..read([_voice(delayS: 2400, count: 48000, id: 'A')]);
      expect(
          t.read([_voice(delayS: 6000, count: 60000, id: 'B')])!.jitterMs, 100,
          reason: 'another receiver id is a new lifetime');
    });

    test("a forwarded share's audio on the leg is not the voice", () {
      final d = NetworkDelaySampler().read([
        _voice(delayS: 48000, count: 96000, id: 'IN-share', mid: '3'),
        _voice(delayS: 1920, count: 96000, id: 'IN-voice', mid: '0'),
      ])!;
      expect(d.jitterMs, 20);
    });

    test('values arriving as strings parse, junk is no value', () {
      final d = NetworkDelaySampler().read([
        _r('T', 'transport', {'selectedCandidatePairId': 'P1'}),
        _r('P1', 'candidate-pair', {'currentRoundTripTime': '0.05'}),
        _r('IN', 'inbound-rtp', {
          'kind': 'audio',
          'jitterBufferDelay': double.nan,
          'jitterBufferEmittedCount': 100,
        }),
      ])!;
      expect(d.rttMs, 50);
      expect(d.jitterMs, isNull);
    });

    testWidgets('the watchdog publishes the delay when it changes and null '
        'when it stops',
        (tester) async {
      final pc = _StatsPc()
        ..stats = [..._selectedPair(0.04), _voice(delayS: 1200, count: 48000)];
      final seen = <NetworkDelay?>[];
      final dog = LinkWatchdog(
        peerConnection: () => pc,
        isPolite: true,
        onHealth: (_) {},
        onDelay: seen.add,
        onRecoverLink: () async {},
        onGiveUp: () {},
      )..start();

      await tester.pump(const Duration(seconds: 2));
      expect(seen, [const NetworkDelay(rttMs: 40, jitterMs: 25)]);

      // The same reading again publishes nothing.
      pc.stats = [..._selectedPair(0.04), _voice(delayS: 2400, count: 96000)];
      await tester.pump(const Duration(seconds: 2));
      expect(seen, hasLength(1));

      pc.stats = [..._selectedPair(0.1), _voice(delayS: 4800, count: 144000)];
      await tester.pump(const Duration(seconds: 2));
      expect(seen.last, const NetworkDelay(rttMs: 100, jitterMs: 50));

      dog.stop();
      expect(seen.last, isNull);
    });
  });

  group('our capture chain', () {
    tearDown(() => CaptureChainDelay.ms.value = null);

    test("reads voice.delayMs and nothing else", () {
      CaptureChainDelay.note({'levelDb': -30.0});
      expect(CaptureChainDelay.ms.value, isNull,
          reason: 'a capture port without the key says nothing');
      CaptureChainDelay.note({
        'voice': {'delayMs': 'fast'}
      });
      expect(CaptureChainDelay.ms.value, isNull);
      CaptureChainDelay.note({
        'voice': {'delayMs': -5}
      });
      expect(CaptureChainDelay.ms.value, isNull);
      CaptureChainDelay.note({
        'voice': <Object?, Object?>{'delayMs': 40}
      });
      expect(CaptureChainDelay.ms.value, 40);
    });

    test('the provider follows it', () {
      final c = ProviderContainer();
      addTearDown(c.dispose);
      expect(c.read(captureChainDelayProvider), isNull);
      CaptureChainDelay.ms.value = 30;
      expect(c.read(captureChainDelayProvider), 30);
    });
  });

  group('the estimate', () {
    test('adds half the round trip, the buffer, the chain, Opus and the devices',
        () {
      final e = _est(rtt: 40, jitter: 30, chain: 20);
      expect(e.networkMs, 20);
      expect(e.opusMs, 26.5);
      expect(e.deviceMs, 20);
      expect(e.totalMs, 20 + 30 + 20 + 26.5 + 20);
      expect(e.shownMs, 117);
      expect(e.complete, isTrue);
    });

    test('Android allows more for its playout path, Opus is the same everywhere',
        () {
      for (final (platform, device) in [
        (TargetPlatform.android, 40.0),
        (TargetPlatform.iOS, 20.0),
        (TargetPlatform.macOS, 20.0),
        (TargetPlatform.linux, 20.0),
        (TargetPlatform.windows, 20.0),
      ]) {
        final e = _est(platform: platform);
        expect(e.deviceMs, device, reason: '$platform');
        expect(e.opusMs, 26.5, reason: '$platform');
      }
    });

    double rowSum(DelayEstimate e) => delayTerms(e)
        .where((t) => t.label != 'Total' && t.value != null)
        .map((t) => double.parse(t.value!.replaceAll(RegExp(r'[<+ ms]'), '')))
        .fold(0.0, (a, b) => a + b);

    test('the rows, then the total, which is what they add up to', () {
      for (final platform in [TargetPlatform.windows, TargetPlatform.android]) {
        final e = _est(rtt: 40, jitter: 30, chain: 20, platform: platform);
        final rows = delayTerms(e);
        expect(rows.map((t) => t.label), [
          'Network',
          'Jitter buffer',
          'Voice processing',
          'Opus packets',
          'Sound devices',
          'Total',
        ]);
        expect(rows[3].value, '26.5 ms');
        expect(rows.last.value, delayBadgeLabel(e));
        expect(rowSum(e).round(), e.shownMs, reason: '$platform');
      }
    });

    test('fractional terms add up as the rows show them', () {
      // The reviewer's case: an odd round trip and a fractional chain
      // (a resampler's d/48) once summed to one more than the rows.
      final e = estimateDelay(const NetworkDelay(rttMs: 25, jitterMs: 30.4),
          chainMs: 32 / 3, platform: TargetPlatform.windows)!;
      expect(delayTerms(e).take(3).map((t) => t.value),
          ['13 ms', '30 ms', '11 ms']);
      expect(rowSum(e), 13 + 30 + 11 + 26.5 + 20);
      expect(e.shownMs, rowSum(e).round());
      expect(delayBadgeLabel(e), '101 ms');
    });

    test('under half a millisecond of network reads as under 1 ms', () {
      final e = _est(rtt: 0.6, jitter: 30, chain: 20);
      expect(delayTerms(e).first.value, '<1 ms');
      expect(e.shownMs, 0 + 30 + 20 + 47);
      expect(delayTerms(_est(rtt: 1.2)).first.value, '1 ms');
    });

    test('no round trip, no figure', () {
      expect(
          estimateDelay(const NetworkDelay(jitterMs: 30),
              chainMs: 20, platform: TargetPlatform.windows),
          isNull);
      expect(
          estimateDelay(null, chainMs: 20, platform: TargetPlatform.windows),
          isNull);
    });

    test('an unknown term leaves a floor and a mark, never a made-up number',
        () {
      final e = _est(rtt: 40, jitter: 30, chain: null);
      expect(e.complete, isFalse);
      expect(e.shownMs, 20 + 30 + 47);
      expect(delayBadgeLabel(e), '97+ ms');
      expect(delayTerms(e)[2].value, isNull, reason: 'shown as $kDelayUnknown');
      expect(delayTerms(e).last.value, '97+ ms');
      expect(_est(jitter: null).complete, isFalse);
    });

    // Bands (Vitalik, Dec 13): under 150 ideal, 150 to 300 acceptable, over
    // 300 to 500 noticeable, over 500 awkward, judged on the number the badge
    // shows. Each edge belongs to the band below it except 150.
    // Devices 20 + Opus 26.5, chain 0, jitter 0: shown = network + 47.
    DelayEstimate shown(int ms, {double? chain = 0}) =>
        _est(rtt: (ms - 47) * 2.0, jitter: 0, chain: chain);

    test('the band edges, pinned on the number the badge shows', () {
      expect(shown(149).shownMs, 149);
      expect(shown(149).level, DelayLevel.ideal);
      expect(shown(150).level, DelayLevel.acceptable);
      expect(shown(300).level, DelayLevel.acceptable);
      expect(shown(301).level, DelayLevel.noticeable);
      expect(shown(500).level, DelayLevel.noticeable);
      expect(shown(501).level, DelayLevel.awkward);
    });

    test('each term is rounded before it counts', () {
      // 102.4 ms of network is a 102 row: 148.5, shown 149.
      expect(_est(rtt: 204.8, jitter: 0, chain: 0).level, DelayLevel.ideal);
      // 102.6 is a 103 row: 149.5, shown 150.
      expect(
          _est(rtt: 205.2, jitter: 0, chain: 0).level, DelayLevel.acceptable);
    });

    test('a floor takes the band of the number it shows', () {
      expect(shown(83, chain: null).level, DelayLevel.ideal);
      expect(shown(200, chain: null).level, DelayLevel.acceptable);
      expect(shown(400, chain: null).level, DelayLevel.noticeable);
      expect(shown(600, chain: null).level, DelayLevel.awkward);
    });

    test('ideal green, acceptable the calmer green, never amber below 300', () {
      expect(delayBadgeKind(DelayLevel.ideal), HollowBadgeKind.success);
      expect(delayBadgeKind(DelayLevel.acceptable), HollowBadgeKind.successSoft);
      expect(delayBadgeKind(DelayLevel.noticeable), HollowBadgeKind.warning);
      expect(delayBadgeKind(DelayLevel.awkward), HollowBadgeKind.error);
    });
  });

  group('a voice room', () {
    const mira = (id: 'dev-mira', master: 'mira', name: 'Mira');
    const sam = (id: 'dev-sam', master: 'sam', name: 'Sam');
    const mine = (id: 'dev-me-phone', master: 'me', name: 'Me');

    test('shows the slowest leg, titled with its person', () {
      final one = roomCallDelay(
          {'dev-mira': const NetworkDelay(rttMs: 40, jitterMs: 20)}, [mira, sam],
          chainMs: 20, platform: TargetPlatform.windows)!;
      expect(one.whose, 'Mira');
      expect(one.master, 'mira');

      final two = roomCallDelay({
        'dev-mira': const NetworkDelay(rttMs: 40, jitterMs: 20),
        'dev-sam': const NetworkDelay(rttMs: 300, jitterMs: 60),
      }, [mira, sam], chainMs: 20, platform: TargetPlatform.windows)!;
      expect(two.whose, 'Sam');
      expect(two.master, 'sam');
      expect(two.estimate.shownMs, 150 + 60 + 20 + 47);
      expect(delaySpoken(two), startsWith('Delay 277 milliseconds, slowest Sam.'));
    });

    test('our own other device is named as ours', () {
      final d = roomCallDelay(
          {'dev-me-phone': const NetworkDelay(rttMs: 40, jitterMs: 20)},
          [mine],
          selfMaster: 'me',
          chainMs: 20,
          platform: TargetPlatform.windows)!;
      expect(d.whose, 'your other device');
    });

    test('no measured leg, no figure', () {
      expect(
          roomCallDelay({}, [mira],
              chainMs: 20, platform: TargetPlatform.windows),
          isNull);
    });
  });

  group('the words', () {
    test('the screen reader hears every row, the unknown ones as unknown', () {
      final full = delaySpoken(
          (estimate: _est(rtt: 40, jitter: 30, chain: 20), whose: 'Mira', master: null));
      expect(
          full,
          'Delay 117 milliseconds. Network 20 milliseconds, Jitter buffer 30 '
          'milliseconds, Voice processing 20 milliseconds, Opus packets 26.5 '
          'milliseconds, Sound devices 20 milliseconds.');

      final partial = delaySpoken(
          (estimate: _est(rtt: 0.4, jitter: null, chain: null), whose: 'Mira', master: null));
      expect(partial, startsWith('Delay 47 or more milliseconds.'));
      expect(partial, contains('Network under 1 millisecond'));
      expect(partial, contains('Jitter buffer unknown'));
      expect(partial, contains('Voice processing unknown'));
    });

    test('no em dash and no colon anywhere the meter speaks', () {
      final all = <String>[
        kDelayUnknown,
        for (final e in [
          _est(),
          _est(jitter: null),
          _est(chain: null),
          _est(rtt: 900),
          _est(rtt: 0.2),
        ]) ...[
          for (final master in [null, 'sam'])
            delaySpoken((estimate: e, whose: 'Mira', master: master)),
          delayBadgeLabel(e),
          for (final t in delayTerms(e)) ...[t.label, t.value ?? ''],
        ],
      ];
      for (final s in all) {
        expect(s, isNot(contains('—')), reason: s);
        expect(s, isNot(contains('–')), reason: s);
        expect(s, isNot(contains(':')), reason: s);
      }
    });
  });

  group('the chain figure belongs to one call', () {
    test('reset forgets it', () {
      CaptureChainDelay.ms.value = 40;
      CaptureChainDelay.reset();
      expect(CaptureChainDelay.ms.value, isNull);
    });

    test('every call and every room starts by forgetting it', () {
      // A call that starts muted reads no chain figure; without the reset it
      // showed the last call's as known.
      String body(String path, String from, String until) {
        final src = File(path).readAsStringSync().replaceAll('\r\n', '\n');
        final start = src.indexOf(from);
        expect(start, isNonNegative, reason: '$path has $from');
        return src.substring(start, src.indexOf(until, start));
      }

      expect(
          body('lib/src/core/providers/call_provider.dart',
              'void _startLinkWatch(String peerId) {', '_linkWatch = LinkWatchdog('),
          contains('CaptureChainDelay.reset();'));
      expect(
          body('lib/src/core/providers/voice_channel_provider.dart',
              'svc.onLinkDelay = ', 'svc.onLegGiveUp'),
          contains('CaptureChainDelay.reset();'));
    });
  });
}
