import 'package:flutter_webrtc/flutter_webrtc.dart';

import 'ice_route_probe.dart';

/// What a watched share's video, and its sound when the leg brings that too, do
/// at this end, as one log line per window (`[HOLLOW-SCREEN] Recv stats:`), from
/// the stats reading the leg already takes. Window figures are deltas since the last line, so a stall shows in
/// the window it happened in; counts since the leg began follow in brackets.
class ShareRecvStats {
  ShareRecvStats({this.every = const Duration(seconds: 5)});

  /// The window between lines.
  final Duration every;

  DateTime? _lastAt;
  Map<String, num> _last = const {};

  /// Counters of the sound in [_last], beside the picture's of the same names.
  static const _soundCounters = [
    'packetsReceived',
    'packetsLost',
    'concealedSamples',
    'jitterBufferDelay',
    'jitterBufferEmittedCount',
  ];

  static const _counters = [
    'framesReceived',
    'framesDecoded',
    'framesDropped',
    'freezeCount',
    'totalFreezesDuration',
    'jitterBufferDelay',
    'jitterBufferEmittedCount',
    'packetsLost',
    'packetsReceived',
    'bytesReceived',
  ];

  /// The line for [stats] read at [now], or null while the window is still
  /// open or the reading holds no inbound video.
  String? note(Iterable<StatsReport> stats, DateTime now) {
    final last = _lastAt;
    if (last != null && now.difference(last) < every) return null;
    StatsReport? video, sound;
    for (final r in stats) {
      final kind = r.values['kind'] ?? r.values['mediaType'];
      final got = r.values['packetsReceived'];
      if (r.type == 'inbound-rtp' && kind == 'audio' && got is num && got > 0) {
        sound = r;
      }
      if (r.type == 'inbound-rtp' && kind == 'video') {
        // Several (a section reused after a rebuild): the one moving most.
        final bytes = r.values['bytesReceived'];
        final best = video?.values['bytesReceived'];
        if (video == null || (bytes is num && (best is! num || bytes > best))) {
          video = r;
        }
      }
    }
    if (video == null) return null;
    final v = video.values;
    final now0 = <String, num>{
      for (final name in _counters)
        if (v[name] is num) name: v[name] as num,
      for (final name in _soundCounters)
        if (sound?.values[name] is num) 's:$name': sound!.values[name] as num,
    };
    final first = last == null;
    final secs = first ? 0.0 : now.difference(last).inMilliseconds / 1000;
    final prev = _last;
    _lastAt = now;
    _last = now0;

    num? delta(String name) {
      final n = now0[name];
      if (n == null) return null;
      final p = prev[name];
      // A counter that went backwards belongs to a new receiver: count it whole.
      return p == null || n < p ? n : n - p;
    }

    String count(String name) {
      final d = delta(name);
      final total = now0[name];
      if (d == null || total == null) return '?';
      return first ? _fmt(total) : '${_fmt(d)} (${_fmt(total)})';
    }

    final decoded = delta('framesDecoded');
    final fps = !first && decoded != null && secs > 0
        ? (decoded / secs).toStringAsFixed(1)
        : _fmt(v['framesPerSecond']);
    String buffered(String of) {
      final delay = delta('${of}jitterBufferDelay');
      final count = delta('${of}jitterBufferEmittedCount');
      return delay != null && count != null && count > 0
          ? '${(delay * 1000 / count).round()}ms'
          : '?';
    }

    final jb = buffered('');
    final freezeSecs = delta('totalFreezesDuration');
    final bytes = delta('bytesReceived');
    final kbps = !first && bytes != null && secs > 0
        ? '${(bytes * 8 / 1000 / secs).round()}'
        : '?';
    final route = iceRouteFromStats(stats.toList());
    return '${_fmt(v['frameWidth'])}x${_fmt(v['frameHeight'])} '
        'fps=$fps received=${count('framesReceived')} '
        'decoded=${count('framesDecoded')} '
        'dropped=${count('framesDropped')} '
        'freezes=${count('freezeCount')}'
        '${freezeSecs == null ? '' : '/${(freezeSecs * 1000).round()}ms'} '
        'jb=$jb lost=${count('packetsLost')} kbps=$kbps '
        'dec=${v['decoderImplementation'] ?? '?'} '
        'pair=${route == null ? '?' : '${route.localType}/${route.remoteType} '
            '${route.proto}'}'
        '${sound == null ? '' : ' sound: packets=${count('s:packetsReceived')} '
            'lost=${count('s:packetsLost')} '
            'concealed=${count('s:concealedSamples')} jb=${buffered('s:')} '
            'level=${_level(sound.values['audioLevel'])} '
            'ahead=${_ahead(sound.values, v)}'}';
  }

  static String _level(Object? v) => v is num ? v.toStringAsFixed(3) : '?';

  /// By how much the sound plays before the picture taken with it, as WebRTC
  /// reckons it; it cannot see a sharer that stamps its sound late.
  static String _ahead(Map<dynamic, dynamic> sound, Map<dynamic, dynamic> v) {
    final s = sound['estimatedPlayoutTimestamp'];
    final p = v['estimatedPlayoutTimestamp'];
    return s is num && p is num ? '${(s - p).round()}ms' : '?';
  }

  static String _fmt(Object? v) => v is num
      ? (v == v.roundToDouble() ? '${v.toInt()}' : v.toStringAsFixed(1))
      : '?';
}
