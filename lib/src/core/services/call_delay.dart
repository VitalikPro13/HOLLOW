import 'package:flutter/foundation.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

/// The network half of a call's delay, read from one leg's `getStats()`.
@immutable
class NetworkDelay {
  /// Round trip of the pair carrying media, in ms. Null until measured.
  final double? rttMs;

  /// Average time a received voice sample waits in the jitter buffer over the
  /// last window, in ms. Null until audio has been played out.
  final double? jitterMs;

  const NetworkDelay({this.rttMs, this.jitterMs});

  @override
  bool operator ==(Object other) =>
      other is NetworkDelay && other.rttMs == rttMs && other.jitterMs == jitterMs;

  @override
  int get hashCode => Object.hash(rttMs, jitterMs);

  @override
  String toString() => 'rtt=${rttMs?.round()}ms jb=${jitterMs?.round()}ms';
}

/// Turns successive `getStats()` readings of one leg into [NetworkDelay].
///
/// Stateful because the jitter buffer figures are lifetime sums: the current
/// wait is the change in `jitterBufferDelay` over the change in
/// `jitterBufferEmittedCount`, so an early spike does not haunt the whole call.
class NetworkDelaySampler {
  String? _reportId;
  double? _prevDelayS;
  double? _prevCount;
  double? _jitterMs;

  /// Forgets the previous reading, for a rebuilt connection.
  void reset() {
    _reportId = null;
    _prevDelayS = null;
    _prevCount = null;
    _jitterMs = null;
  }

  /// The delay in [stats], or null when neither half can be read.
  NetworkDelay? read(List<StatsReport> stats) {
    final rtt = _rttMs(stats);
    final jitter = _readJitter(stats);
    if (rtt == null && jitter == null) return null;
    // Whole milliseconds: finer moves would republish every reading.
    return NetworkDelay(
        rttMs: rtt?.roundToDouble(), jitterMs: jitter?.roundToDouble());
  }

  double? _readJitter(List<StatsReport> stats) {
    final voice = _voiceInbound(stats);
    if (voice == null) return _jitterMs;
    final delayS = _num(voice.values['jitterBufferDelay']);
    final count = _num(voice.values['jitterBufferEmittedCount']);
    if (delayS == null || count == null) return _jitterMs;

    final prevDelay = _prevDelayS;
    final prevCount = _prevCount;
    final sameReceiver = voice.id == _reportId;
    _reportId = voice.id;
    _prevDelayS = delayS;
    _prevCount = count;

    if (!sameReceiver ||
        prevDelay == null ||
        prevCount == null ||
        count < prevCount ||
        delayS < prevDelay) {
      // A first reading, or a receiver that started over: its lifetime
      // average is all there is.
      if (count > 0) _jitterMs = delayS * 1000.0 / count;
      return _jitterMs;
    }
    final dCount = count - prevCount;
    // No samples played out this window (the sender is silent or gone): the
    // last figure still describes the buffer.
    if (dCount > 0) _jitterMs = (delayS - prevDelay) * 1000.0 / dCount;
    return _jitterMs;
  }

  /// The voice's inbound audio report. A voice-room leg can also carry a
  /// forwarded share's audio; the voice is the leg's first audio section,
  /// so the lowest `mid` wins.
  static StatsReport? _voiceInbound(List<StatsReport> stats) {
    StatsReport? best;
    int? bestMid;
    for (final r in stats) {
      if (r.type != 'inbound-rtp') continue;
      final kind = r.values['kind'] ?? r.values['mediaType'];
      if (kind != 'audio') continue;
      final mid = int.tryParse('${r.values['mid']}');
      if (best == null ||
          (mid != null && (bestMid == null || mid < bestMid))) {
        best = r;
        bestMid = mid;
      }
    }
    return best;
  }

  /// The selected pair's round trip; the far end's RTCP figure when the pair
  /// has none yet.
  static double? _rttMs(List<StatsReport> stats) {
    String? selected;
    for (final r in stats) {
      if (r.type != 'transport') continue;
      final id = r.values['selectedCandidatePairId'];
      if (id is String && id.isNotEmpty) {
        selected = id;
        break;
      }
    }
    double? pairRtt;
    for (final r in stats) {
      if (r.type != 'candidate-pair') continue;
      final isIt = selected != null
          ? r.id == selected
          : r.values['state'] == 'succeeded' && r.values['nominated'] == true;
      if (!isIt) continue;
      pairRtt = _num(r.values['currentRoundTripTime']);
      if (pairRtt != null) break;
    }
    if (pairRtt != null) return pairRtt * 1000.0;
    for (final r in stats) {
      if (r.type != 'remote-inbound-rtp') continue;
      final kind = r.values['kind'] ?? r.values['mediaType'];
      if (kind != 'audio') continue;
      final rtt = _num(r.values['roundTripTime']);
      if (rtt != null) return rtt * 1000.0;
    }
    return null;
  }

  static double? _num(Object? raw) => switch (raw) {
        final num n when n.isFinite && n >= 0 => n.toDouble(),
        final String s => switch (double.tryParse(s)) {
            final double d when d.isFinite && d >= 0 => d,
            _ => null,
          },
        _ => null,
      };
}

/// Our own capture chain's delay (`voice.delayMs` from `getCaptureLevel`),
/// process-wide like the chain itself. Null while no reading has carried it:
/// a build whose capture port predates the key, or no capture yet.
class CaptureChainDelay {
  CaptureChainDelay._();

  static final ValueNotifier<double?> ms = ValueNotifier<double?>(null);

  /// Notes the chain delay in one `getCaptureLevel` answer, if it says one.
  /// Forgets the figure, at the start of every call and room: the poll skips
  /// its read while muted, so a call that starts muted would otherwise show
  /// the last call's figure as known.
  static void reset() => ms.value = null;

  static void note(Map<dynamic, dynamic> level) {
    final voice = level['voice'];
    if (voice is! Map) return;
    final raw = voice['delayMs'];
    if (raw is num && raw.isFinite && raw >= 0) ms.value = raw.toDouble();
  }

  /// `Helper.getCaptureLevel`, noting the chain delay on the way through, so
  /// the speaking poll already running carries it and nothing polls twice.
  static Future<Map<String, dynamic>> readCaptureLevel() async {
    final level = await Helper.getCaptureLevel();
    note(level);
    return level;
  }
}

/// How a delay reads in conversation (Vitalik's bands, after ITU-T G.114):
/// under 150 ms ideal, 150 to 300 acceptable, over 300 to 500 noticeable,
/// over 500 awkward.
enum DelayLevel { ideal, acceptable, noticeable, awkward }

const int kDelayIdealBelowMs = 150;
const int kDelayAcceptableUpToMs = 300;
const int kDelayNoticeableUpToMs = 500;

/// What Opus holds before a packet leaves, which no stat reports: 20 ms of
/// sound per packet plus 6.5 ms of look-ahead.
const double kOpusPacketMs = 26.5;

/// The sound card on each end, which no stat reports either. WebRTC moves
/// audio in 10 ms blocks each way and the OS mixer adds about one period on
/// desktop and iOS, so about 20 ms for both ends; Android's playout path
/// (AAudio or OpenSL through the mixer) typically adds 30 to 50 ms, so 40 there.
double soundDeviceAllowanceMs(TargetPlatform platform) =>
    platform == TargetPlatform.android ? 40 : 20;

/// Estimated mouth-to-ear delay of the voice WE hear, term by term.
@immutable
class DelayEstimate {
  /// One way across the network, taken as half the round trip.
  final double networkMs;

  /// Null until the leg has played out audio.
  final double? jitterMs;

  /// The far side's capture chain, estimated with OUR chain's delay (the far
  /// side does not tell us its own). Null while our capture has not said.
  final double? processingMs;

  /// [kOpusPacketMs], a fixed figure.
  final double opusMs;

  /// [soundDeviceAllowanceMs], an estimate.
  final double deviceMs;

  const DelayEstimate({
    required this.networkMs,
    required this.jitterMs,
    required this.processingMs,
    required this.opusMs,
    required this.deviceMs,
  });

  /// Every term is known. Otherwise [totalMs] is a floor.
  bool get complete => jitterMs != null && processingMs != null;

  /// The sum of the rows as the breakdown shows them: each measured term in
  /// whole ms, the fixed Opus figure as it is.
  double get totalMs =>
      networkMs.round() +
      (jitterMs?.round() ?? 0) +
      (processingMs?.round() ?? 0) +
      opusMs +
      deviceMs;

  /// The whole number the badge and the Total row show.
  int get shownMs => totalMs.round();

  /// The band of [shownMs], a floor included: the "+" and the unknown rows
  /// say what is missing.
  DelayLevel get level {
    final shown = shownMs;
    if (shown < kDelayIdealBelowMs) return DelayLevel.ideal;
    if (shown <= kDelayAcceptableUpToMs) return DelayLevel.acceptable;
    if (shown <= kDelayNoticeableUpToMs) return DelayLevel.noticeable;
    return DelayLevel.awkward;
  }

  @override
  bool operator ==(Object other) =>
      other is DelayEstimate &&
      other.networkMs == networkMs &&
      other.jitterMs == jitterMs &&
      other.processingMs == processingMs &&
      other.opusMs == opusMs &&
      other.deviceMs == deviceMs;

  @override
  int get hashCode =>
      Object.hash(networkMs, jitterMs, processingMs, opusMs, deviceMs);
}

/// The estimate for one leg. Null until its round trip is known: without the
/// network term there is no honest figure to show.
DelayEstimate? estimateDelay(
  NetworkDelay? net, {
  required double? chainMs,
  required TargetPlatform platform,
}) {
  final rtt = net?.rttMs;
  if (rtt == null) return null;
  return DelayEstimate(
    networkMs: rtt / 2,
    jitterMs: net!.jitterMs,
    processingMs: chainMs,
    opusMs: kOpusPacketMs,
    deviceMs: soundDeviceAllowanceMs(platform),
  );
}
