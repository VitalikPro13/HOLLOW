/// A share leg's fast failover ("suspect-fast"): a leg is declared dead only
/// when NOTHING arrives on its transport for 3 s. A Windows peer with several
/// adapters (each with its own TURN allocation) holds several succeeded,
/// nominated relay pairs; judging one that carries nothing called every
/// healthy relayed leg dead about 3 s after it connected.
library;

// fake_async ships with flutter_test (a transitive dependency).
// ignore: depend_on_referenced_packages
import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

StatsReport _r(String id, String type, Map<String, dynamic> values) =>
    StatsReport(id, type, 0, values);

/// One pair's inbound counters.
StatsReport _pair(String id,
        {required int t,
        bool nominated = true,
        String state = 'succeeded',
        int bytes = 0}) =>
    _r(id, 'candidate-pair', {
      'state': state,
      'nominated': nominated,
      'responsesReceived': t,
      'requestsReceived': t,
      'packetsReceived': bytes ~/ 1000,
      'bytesReceived': bytes,
      'localCandidateId': 'L$id',
      'remoteCandidateId': 'R$id',
    });

final _logs = <String>[];

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));
  setUp(_logs.clear);
  tearDown(() => ScreenShareService.debugNow = DateTime.now);

  /// A watched leg on a fake connection whose reading at [second] is
  /// [reading]; runs it for [seconds] and says when it was declared dead.
  int? runLeg(List<StatsReport> Function(int second) reading,
      {int seconds = 60}) {
    int? deadAt;
    fakeAsync((async) {
      final start = DateTime(2026, 12, 12);
      ScreenShareService.debugNow = () => start.add(async.elapsed);
      final pc = _Pc(() => reading(async.elapsed.inSeconds));
      final leg = ScreenShareService(localPeerId: 'me', iceServers: const {})
        ..debugAdoptIncomingPc(pc)
        ..onDisconnected = () => deadAt ??= async.elapsed.inSeconds;
      leg.debugConnectionState(
          RTCPeerConnectionState.RTCPeerConnectionStateConnected);
      async.elapse(Duration(seconds: seconds));
      leg.onDisconnected = null;
      leg.debugConnectionState(
          RTCPeerConnectionState.RTCPeerConnectionStateClosed);
      async.flushTimers();
    });
    return deadAt;
  }

  test('a relayed leg on a Windows peer with several relay pairs, media on '
      'the one the transport selected, is never called dead', () {
    final dead = runLeg((s) => [
          // Allocated on another adapter, nominated first, carries nothing.
          _pair('P1', t: 1),
          _pair('P2', t: 1 + s ~/ 2, bytes: 3000 + 40000 * s),
          _r('T', 'transport', {'selectedCandidatePairId': 'P2'}),
        ]);
    expect(dead, isNull);
  });

  test('without a selected pair in the reading, any pair still hearing the '
      'peer keeps the leg alive', () {
    final dead = runLeg((s) => [
          _pair('P2', t: 1 + s ~/ 2, bytes: 3000 + 40000 * s, nominated: false),
          _pair('P1', t: 1, nominated: false),
        ]);
    expect(dead, isNull);
  });

  test('a still screen keeps the leg alive on consent checks alone', () {
    final dead = runLeg((s) => [
          _pair('P1', t: 1),
          _pair('P2', t: 1 + (s * 2) ~/ 5, bytes: 9000),
          _r('T', 'transport', {'selectedCandidatePairId': 'P2'}),
        ]);
    expect(dead, isNull);
  });

  test('a peer that went silent is declared dead within about 4 s, whatever '
      'pair the transport names', () {
    const silentFrom = 10;
    int at(int s) => s < silentFrom ? s : silentFrom;
    final dead = runLeg((s) => [
          _pair('P1', t: 1),
          _pair('P2',
              t: 1 + at(s), bytes: 3000 + 40000 * at(s), state:
              s < silentFrom + 2 ? 'succeeded' : 'failed'),
          _r('T', 'transport', {'selectedCandidatePairId': 'P2'}),
        ]);
    expect(dead, isNotNull);
    expect(dead! - silentFrom, inInclusiveRange(3, 5));
    expect(_logs.where((l) => l.contains('suspect-fast')), hasLength(1));
  });

  test('a watched leg logs what it receives every 5 s', () {
    runLeg((s) => [
          _pair('P2', t: 1 + s, bytes: 3000 + 40000 * s),
          _r('V', 'inbound-rtp',
              {'kind': 'video', 'framesDecoded': 30 * s, 'bytesReceived': s}),
        ]);
    final lines = _logs.where((l) => l.contains('Recv stats:')).toList();
    expect(lines.length, inInclusiveRange(11, 13));
    expect(lines.last, contains('fps=30.0'));
  });

  test('pairs our own late candidates add, with nothing received, are no '
      'sign of life', () {
    const silentFrom = 10;
    final dead = runLeg((s) => [
          _pair('P2',
              t: 1 + (s < silentFrom ? s : silentFrom),
              bytes: 3000 + 40000 * (s < silentFrom ? s : silentFrom)),
          for (var n = silentFrom; n <= s; n++) _pair('N$n', t: 0),
        ]);
    expect(dead, isNotNull);
    expect(dead! - silentFrom, inInclusiveRange(3, 5));
  });

  test('a pair whose connection is re-made under the same id still counts '
      'once its counters rise again', () {
    final dead = runLeg((s) => [
          if (s < 20)
            _pair('P2', t: 100000 + s, bytes: 900000000 + 40000 * s)
          else
            _pair('P2', t: s - 20, bytes: 40000 * (s - 20)),
        ]);
    expect(dead, isNull);
  });

  test('#202: a leg fed 400 KB/s that reads no video packet is reported '
      'blind once, and stays open for its owner to replace', () {
    final blindAt = <int>[];
    int? deadAt;
    fakeAsync((async) {
      final start = DateTime(2026, 12, 14);
      ScreenShareService.debugNow = () => start.add(async.elapsed);
      final pc = _Pc(() => [
            _pair('P2',
                t: 1 + async.elapsed.inSeconds,
                bytes: 3000 + 400000 * async.elapsed.inSeconds),
          ]);
      final leg = ScreenShareService(localPeerId: 'me', iceServers: const {})
        ..debugAdoptIncomingPc(pc)
        ..onBlind = ((_) => blindAt.add(async.elapsed.inSeconds))
        ..onDisconnected = () => deadAt ??= async.elapsed.inSeconds;
      leg.debugConnectionState(
          RTCPeerConnectionState.RTCPeerConnectionStateConnected);
      async.elapse(const Duration(seconds: 40));
      leg.onDisconnected = null;
      leg.debugConnectionState(
          RTCPeerConnectionState.RTCPeerConnectionStateClosed);
      async.flushTimers();
    });
    expect(blindAt, hasLength(1));
    expect(blindAt.single, inInclusiveRange(8, 10));
    expect(deadAt, isNull, reason: 'packets arrive: the transport is alive');
    expect(_logs.where((l) => l.contains('Blind leg:')), hasLength(1));
  });

  test('a pair that drops out of the reading is no sign of life', () {
    const silentFrom = 10;
    final dead = runLeg((s) => [
          if (s < silentFrom + 1) _pair('P1', t: 1),
          _pair('P2',
              t: 1 + (s < silentFrom ? s : silentFrom),
              bytes: 3000 + 40000 * (s < silentFrom ? s : silentFrom)),
        ]);
    expect(dead, isNotNull);
    expect(dead! - silentFrom, inInclusiveRange(3, 5));
  });
}

class _Pc extends Fake implements RTCPeerConnection {
  _Pc(this.reading);
  final List<StatsReport> Function() reading;
  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async =>
      reading();
  @override
  Future<void> close() async {}
  @override
  Future<void> dispose() async {}
}

class _Api implements RustLibApi {
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async =>
      _logs.add(message);

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
