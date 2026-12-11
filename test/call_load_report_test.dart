// e16-s7 (D06, A-S7-7): the call load the storage node's uploader reads comes
// from the samples the link watchdogs already take (summed bitrate, the worst
// loss and round trip, the lowest available rate, fresh links only), and a
// push that throws never stops a watchdog's sampling.
// fake_async ships with flutter_test (a transitive dependency).
// ignore: depend_on_referenced_packages
import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/call_load_report.dart';
import 'package:hollow/src/core/services/link_watchdog.dart';
import 'package:hollow/src/core/services/media_quality_probe.dart';
import 'package:hollow/src/rust/frb_generated.dart';

class _StatsPc implements RTCPeerConnection {
  int reads = 0;
  int bytesSent = 0;

  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async {
    reads++;
    bytesSent += 50000;
    return [
      StatsReport('o', 'outbound-rtp', 0, {'kind': 'audio', 'bytesSent': bytesSent}),
      StatsReport('r', 'remote-inbound-rtp', 0,
          {'kind': 'audio', 'fractionLost': 0.01, 'roundTripTime': 0.05}),
      StatsReport('p', 'candidate-pair', 0,
          {'state': 'succeeded', 'availableOutgoingBitrate': 900000}),
    ];
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Throws implements RustLibApi {
  int calls = 0;
  @override
  void crateApiStorageNodeStorageNodeCallLoad(
      {required BigInt outBps, BigInt? availOutBps, double? lossOut, int? rttMs}) {
    calls++;
    throw StateError('rust is gone');
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

MediaQualitySample _s({
  int? out,
  int? avail,
  double? audioLoss,
  double? videoLoss,
  double? rtt,
}) =>
    MediaQualitySample(
      outBps: out,
      availableOutgoingBps: avail,
      audioLossOut: audioLoss,
      videoLossOut: videoLoss,
      rttMs: rtt,
    );

void main() {
  group('aggregation', () {
    late DateTime now;
    late List<CallLoad> pushed;
    late CallLoadReport report;
    setUp(() {
      now = DateTime(2026, 11, 23, 12);
      pushed = [];
      report = CallLoadReport(push: pushed.add, now: () => now);
    });

    test('sums the bitrate, keeps the worst loss and rtt, the lowest room', () {
      final a = Object(), b = Object(), c = Object();
      report.note(a, _s(out: 600000, avail: 2000000, audioLoss: 0.01, rtt: 40));
      report.note(b, _s(out: 400000, avail: 800000, videoLoss: 0.07, rtt: 120.4));
      report.note(c, _s(audioLoss: 0.02));
      expect(
          report.aggregate(),
          const CallLoad(
              outBps: 1000000, availOutBps: 800000, lossOut: 0.07, rttMs: 120));
    });

    test('a link not sampled lately drops out; a stopped one at once', () {
      final a = Object(), b = Object();
      report.note(a, _s(out: 100));
      now = now.add(const Duration(seconds: 4));
      report.note(b, _s(out: 200));
      now = now.add(const Duration(seconds: 3)); // a is 7 s old, b 3 s
      expect(report.aggregate()!.outBps, 200);
      report.forget(b);
      expect(report.aggregate(), isNull);
      expect(report.linkCount, 0);
    });

    test('pushes at most about once a second, the newest aggregate', () {
      final a = Object(), b = Object();
      report.note(a, _s(out: 100));
      report.note(b, _s(out: 200)); // same instant: skipped
      expect(pushed.map((l) => l.outBps), [100]);
      now = now.add(const Duration(seconds: 1));
      report.note(b, _s(out: 300));
      expect(pushed.map((l) => l.outBps), [100, 400]);
    });

    test('a push that throws is swallowed', () {
      final r = CallLoadReport(
          push: (_) => throw StateError('boom'), now: () => now);
      expect(() => r.note(Object(), _s(out: 1)), returnsNormally);
    });
  });

  test('the probe reads the outgoing rate from bytesSent, no extra stats', () {
    fakeAsync((async) {
      final pc = _StatsPc();
      final probe =
          MediaQualityProbe(now: async.getClock(DateTime(2026)).now);
      MediaQualitySample? first, second;
      probe.sample(pc).then((s) => first = s);
      async.elapse(const Duration(seconds: 2));
      probe.sample(pc).then((s) => second = s);
      async.flushMicrotasks();
      expect(first!.outBps, isNull, reason: 'one sample has no rate');
      expect(second!.outBps, 200000); // 50 000 bytes in 2 s
      expect(pc.reads, 2);
    });
  });

  test("a throwing Rust call never stops a watchdog's stats loop", () {
    final rust = _Throws();
    RustLib.initMock(api: rust);
    final saved = CallLoadReport.instance;
    addTearDown(() => CallLoadReport.instance = saved);
    fakeAsync((async) {
      CallLoadReport.instance =
          CallLoadReport(now: async.getClock(DateTime(2026)).now);
      final pc = _StatsPc();
      final dog = LinkWatchdog(
        peerConnection: () => pc,
        isPolite: true,
        onHealth: (_) {},
        onRecoverLink: () async {},
        onGiveUp: () {},
      );
      dog.start();
      async.elapse(const Duration(seconds: 12));
      // Sampled every other 1 s tick, and pushed each time a second apart.
      expect(pc.reads, greaterThanOrEqualTo(5));
      expect(rust.calls, greaterThanOrEqualTo(4));
      final before = pc.reads;
      async.elapse(const Duration(seconds: 4));
      expect(pc.reads, greaterThan(before), reason: 'still sampling');
      dog.stop();
      expect(CallLoadReport.instance.linkCount, 0);
    });
  });
}
