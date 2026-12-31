import 'package:flutter_webrtc/flutter_webrtc.dart';

import 'call_delay.dart';
import 'camera_lane.dart';
import 'ice_route_probe.dart';
import 'video_quality_ladder.dart';

/// Reads one peer connection's `getStats()` and turns it into the two verdicts
/// the resilience machinery needs: is this link degraded (the flair), and can
/// it still carry the picture (the video ladder).
///
/// Stateful on purpose: inbound loss is only reported as a running total, so a
/// rate needs the previous sample to subtract from, and a fresh probe would
/// report a call's whole lifetime of loss as though it just happened.
///
/// Every field is read defensively, because stats key names and types differ
/// between the desktop, Android and iOS backends. A missing value means "no
/// opinion" and never zero: a probe that invented a zero would report a
/// perfect link as catastrophic loss, or a dying one as fine.
class MediaQualityProbe {
  MediaQualityProbe({DateTime Function()? now}) : _now = now ?? DateTime.now;

  final DateTime Function() _now;

  /// Cumulative counters from the previous sample, for the inbound rate.
  int? _prevPacketsLost;
  int? _prevPacketsReceived;
  final NetworkDelaySampler _delay = NetworkDelaySampler();

  /// The camera's frame counters in the previous sample, and whose they were.
  ({String sender, int encoded, int captured})? _prevFrames;

  /// Bytes sent so far and when, for the outgoing rate (S7's call load).
  int? _prevBytesSent;
  DateTime? _prevSentAt;

  /// Forgets the previous sample, for a rebuilt peer connection: its counters
  /// restart at zero, and subtracting the old ones yields a negative rate that
  /// reads as a suspiciously perfect link.
  void reset() {
    _prevPacketsLost = null;
    _prevPacketsReceived = null;
    _prevFrames = null;
    _prevBytesSent = null;
    _prevSentAt = null;
    _delay.reset();
  }

  /// Takes one sample. Null when the connection is gone or stats are
  /// unreadable, which `getStats()` signals by throwing once a PC is closed.
  Future<MediaQualitySample?> sample(RTCPeerConnection pc) async {
    final List<StatsReport> stats;
    try {
      stats = await pc.getStats();
    } catch (_) {
      return null;
    }

    double? audioLossOut;
    double? videoLossOut;
    double? rttMs;
    int? availableOut;
    int? packetsLost;
    int? packetsReceived;
    var sendingVideo = false;
    StatsReport? cameraOut;
    final sources = <String, Map<dynamic, dynamic>>{};
    int? bytesSent;

    for (final report in stats) {
      final v = report.values;
      switch (report.type) {
        case 'remote-inbound-rtp':
          // The far end's report card on what WE sent, the only loss figure
          // that describes our uplink.
          final loss = _asDouble(v['fractionLost']);
          final kind = _kindOf(v);
          if (kind == 'audio') {
            audioLossOut = loss ?? audioLossOut;
          } else if (kind == 'video') {
            videoLossOut = loss ?? videoLossOut;
          }
          rttMs ??= _secondsToMs(_asDouble(v['roundTripTime']));

        case 'inbound-rtp':
          if (_kindOf(v) != 'audio') continue;
          packetsLost = _asInt(v['packetsLost']) ?? packetsLost;
          packetsReceived = _asInt(v['packetsReceived']) ?? packetsReceived;

        case 'outbound-rtp':
          final sent = _asInt(v['bytesSent']);
          if (sent != null) bytesSent = (bytesSent ?? 0) + sent;
          if (_kindOf(v) != 'video') continue;
          sendingVideo = true;
          // A retired section stays listed until the next offer, no source.
          if (cameraOut == null || v['mediaSourceId'] != null) {
            cameraOut = report;
          }

        case 'media-source':
          if (_kindOf(v) == 'video') sources[report.id] = v;

        case 'candidate-pair':
          if (v['state'] != 'succeeded') continue;
          availableOut =
              _asInt(v['availableOutgoingBitrate']) ?? availableOut;
          final pairRtt = _secondsToMs(_asDouble(v['currentRoundTripTime']));
          if (pairRtt != null) rttMs = pairRtt;
      }
    }

    final audioLossIn = _inboundLossRate(packetsLost, packetsReceived);

    return MediaQualitySample(
      audioLossOut: audioLossOut,
      audioLossIn: audioLossIn,
      videoLossOut: videoLossOut,
      rttMs: rttMs,
      availableOutgoingBps: availableOut,
      isSendingVideo: sendingVideo,
      route: iceRouteFromStats(stats),
      outBps: _outgoingRate(bytesSent, _now()),
      delay: _delay.read(stats),
      camera: cameraOut == null ? null : _cameraIn(cameraOut, sources),
    );
  }

  CameraReading _cameraIn(
      StatsReport out, Map<String, Map<dynamic, dynamic>> sources) {
    final v = out.values;
    final source = sources[v['mediaSourceId']] ??
        (sources.length == 1 ? sources.values.single : const {});
    final encoded = _asInt(v['framesEncoded']);
    final captured = _asInt(source['frames']);
    double? share;
    final prev = _prevFrames;
    _prevFrames = encoded == null || captured == null
        ? null
        : (sender: out.id, encoded: encoded, captured: captured);
    if (prev != null && encoded != null && captured != null &&
        prev.sender == out.id) {
      final dEncoded = encoded - prev.encoded;
      final dCaptured = captured - prev.captured;
      if (dEncoded >= 0 && dCaptured > 0) share = dEncoded / dCaptured;
    }
    final limitedBy = v['qualityLimitationReason'];
    return CameraReading(
      width: _asInt(source['width']),
      height: _asInt(source['height']),
      capturedFps: _asDouble(source['framesPerSecond']),
      sentWidth: _asInt(v['frameWidth']),
      sentHeight: _asInt(v['frameHeight']),
      encodedShare: share,
      limitedBy: limitedBy is String ? limitedBy : null,
    );
  }

  /// Outgoing bits per second since the previous sample, from the summed
  /// `bytesSent` counters.
  int? _outgoingRate(int? sent, DateTime at) {
    final prev = _prevBytesSent;
    final prevAt = _prevSentAt;
    _prevBytesSent = sent;
    _prevSentAt = sent == null ? null : at;
    if (sent == null || prev == null || prevAt == null) return null;
    final ms = at.difference(prevAt).inMilliseconds;
    // A counter that went backwards is a rebuilt connection.
    if (ms <= 0 || sent < prev) return null;
    return ((sent - prev) * 8 * 1000 / ms).round();
  }

  /// Inbound loss as a rate over the interval, from two cumulative counters.
  double? _inboundLossRate(int? lost, int? received) {
    if (lost == null || received == null) return null;
    final prevLost = _prevPacketsLost;
    final prevReceived = _prevPacketsReceived;
    _prevPacketsLost = lost;
    _prevPacketsReceived = received;
    if (prevLost == null || prevReceived == null) return null;

    final dLost = lost - prevLost;
    final dReceived = received - prevReceived;
    // A counter that went backwards means the PC was rebuilt under us, and a
    // window with no arrivals says nothing about loss either way.
    if (dLost < 0 || dReceived < 0) return null;
    final total = dLost + dReceived;
    if (total <= 0) return null;
    return dLost / total;
  }

  static String? _kindOf(Map<dynamic, dynamic> v) =>
      (v['kind'] ?? v['mediaType']) as String?;

  static double? _asDouble(Object? raw) => switch (raw) {
        final double d => d,
        final int i => i.toDouble(),
        final String s => double.tryParse(s),
        _ => null,
      };

  static int? _asInt(Object? raw) => switch (raw) {
        final int i => i,
        final double d => d.round(),
        final String s => int.tryParse(s) ?? double.tryParse(s)?.round(),
        _ => null,
      };

  static double? _secondsToMs(double? seconds) =>
      seconds == null ? null : seconds * 1000.0;
}

/// One reading of a link's health.
class MediaQualitySample {
  /// Fraction of OUR audio the far end reported lost, 0..1. Null until the
  /// remote report arrives.
  final double? audioLossOut;

  /// Fraction of THEIR audio we lost over the last interval, 0..1.
  final double? audioLossIn;

  /// Fraction of OUR video the far end reported lost, 0..1.
  final double? videoLossOut;

  final double? rttMs;
  final int? availableOutgoingBps;

  /// Whether a video sender is actually active. Without it, a governor would
  /// keep adjusting a camera that is switched off.
  final bool isSendingVideo;

  /// The pair carrying media, read from the same stats so the route badge
  /// costs no extra native round trip.
  final IceRoute? route;

  /// Outgoing media bits per second over the last interval (every
  /// outbound-rtp stream); null until two samples exist.
  final int? outBps;
  /// The network half of the call delay meter, from the same reading.
  final NetworkDelay? delay;

  /// Our own camera on this leg; null while none is sent.
  final CameraReading? camera;

  const MediaQualitySample({
    this.audioLossOut,
    this.audioLossIn,
    this.videoLossOut,
    this.rttMs,
    this.availableOutgoingBps,
    this.isSendingVideo = false,
    this.route,
    this.outBps,
    this.delay,
    this.camera,
  });

  /// The worst loss figure in either direction. What the flair keys on: the
  /// user does not care which way the packets went missing.
  double get worstLoss {
    var worst = 0.0;
    for (final l in [audioLossOut, audioLossIn]) {
      if (l != null && l > worst) worst = l;
    }
    return worst;
  }

  /// Whether this reading should raise the "unstable connection" flair.
  ///
  /// Audio loss, not video loss: the video ladder exists precisely so video
  /// loss is absorbed by dropping quality, and flagging the call unstable on
  /// every quality step would cry wolf. Once AUDIO is losing packets the user
  /// can hear it.
  bool get isDegraded => worstLoss >= 0.05 || (rttMs ?? 0) >= 500;

  /// This reading as the video ladder wants it.
  VideoSendSample get videoSample => VideoSendSample(
        // Video loss when the far end reports it, audio loss as the stand-in
        // before the first video report lands: they share one uplink, so
        // audio loss is evidence about the video's path too.
        fractionLost: videoLossOut ?? audioLossOut ?? 0.0,
        availableOutgoingBps: availableOutgoingBps,
        roundTripMs: rttMs,
      );

  @override
  String toString() => 'loss out=${_pct(audioLossOut)} in=${_pct(audioLossIn)} '
      'video=${_pct(videoLossOut)} rtt=${rttMs?.round()}ms '
      'avail=${availableOutgoingBps == null ? '?' : '${(availableOutgoingBps! / 1000).round()}kbps'}';

  static String _pct(double? v) =>
      v == null ? '?' : '${(v * 100).toStringAsFixed(1)}%';
}
