/// A watched share's received-video line (`[HOLLOW-SCREEN] Recv stats:`):
/// window deltas, totals, and the pair the media rides.
library;

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/share_recv_stats.dart';

StatsReport _r(String id, String type, Map<String, dynamic> values) =>
    StatsReport(id, type, 0, values);

List<StatsReport> _reading(
        {required int decoded,
        int received = -1,
        int dropped = 0,
        int freezes = 0,
        double freezeSecs = 0,
        double jbSecs = 0,
        int jbCount = 0,
        int bytes = 0}) =>
    [
      _r('T', 'transport', {'selectedCandidatePairId': 'P'}),
      _r('P', 'candidate-pair', {
        'state': 'succeeded',
        'localCandidateId': 'L',
        'remoteCandidateId': 'R',
      }),
      _r('L', 'local-candidate', {'candidateType': 'relay', 'protocol': 'udp'}),
      _r('R', 'remote-candidate', {'candidateType': 'relay'}),
      _r('A', 'inbound-rtp', {'kind': 'audio', 'bytesReceived': 999999999}),
      _r('V', 'inbound-rtp', {
        'kind': 'video',
        'frameWidth': 1920,
        'frameHeight': 1080,
        'framesPerSecond': 30,
        'framesReceived': received < 0 ? decoded : received,
        'framesDecoded': decoded,
        'framesDropped': dropped,
        'freezeCount': freezes,
        'totalFreezesDuration': freezeSecs,
        'jitterBufferDelay': jbSecs,
        'jitterBufferEmittedCount': jbCount,
        'packetsLost': 0,
        'bytesReceived': bytes,
        'decoderImplementation': 'libvpx',
      }),
    ];

void main() {
  final t0 = DateTime(2026, 12, 12, 10);

  test('one line per window, with what the window received and decoded',
      () {
    final s = ShareRecvStats();
    final first = s.note(_reading(decoded: 30, jbSecs: 1.5, jbCount: 30), t0);
    expect(first, startsWith('1920x1080 fps=30 received=30 decoded=30 '));
    expect(first, contains('pair=relay/relay udp'));
    expect(
        s.note(_reading(decoded: 60), t0.add(const Duration(seconds: 2))),
        isNull,
        reason: 'the window is still open');
    final line = s.note(
        _reading(
            decoded: 180,
            received: 190,
            dropped: 4,
            freezes: 1,
            freezeSecs: 0.4,
            jbSecs: 9,
            jbCount: 180,
            bytes: 3125000),
        t0.add(const Duration(seconds: 5)));
    expect(
        line,
        '1920x1080 fps=30.0 received=160 (190) decoded=150 (180) '
        'dropped=4 (4) freezes=1 (1)/400ms jb=50ms lost=0 (0) kbps=5000 '
        'dec=libvpx pair=relay/relay udp');
  });

  test('nothing without received video', () {
    final s = ShareRecvStats();
    expect(
        s.note([
          _r('A', 'inbound-rtp', {'kind': 'audio', 'bytesReceived': 10}),
        ], t0),
        isNull);
  });
}
