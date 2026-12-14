import 'package:flutter_webrtc/flutter_webrtc.dart';

/// Whether a watched share leg is BLIND: connected, with media reaching it, yet
/// nothing ever shows. The liveness watchdog cannot see it, because packets DO
/// arrive (#202: a forwarder leg whose every packet failed SRTP authentication
/// played the share's audio over a black picture until the viewer gave up).
///
/// Two signs, each judged against our own clock from the stats reading the
/// watchdog already takes:
/// - bytes keep reaching the leg's candidate pairs, beyond what its audio
///   receiver reads, while the video receiver counts no new packet (packets
///   that fail SRTP never reach a receiver);
/// - whole frames keep arriving while none decodes.
///
/// A static share sends little and decodes what it sends; padding authenticates
/// and counts as packets. Neither looks blind.
class ShareBlindLeg {
  ShareBlindLeg({
    this.after = const Duration(seconds: 8),
    this.minBytes = 64 * 1024,
    this.minFrames = 10,
  });

  /// How long a sign must hold before the leg is called blind.
  final Duration after;

  /// Bytes that must reach the pairs, unread, within one [after] window.
  final int minBytes;

  /// Frames that must arrive, undecoded, within one [after] window.
  final int minFrames;

  DateTime? _packetsMovedAt;
  DateTime? _decodedMovedAt;
  int _unreadBytes = 0;
  num _undecodedFrames = 0;
  num? _packets;
  num? _decoded;
  num? _frames;
  num? _audio;
  final Map<String, num> _pairBytes = {};
  bool _fired = false;

  /// The reason, ONCE, at the reading that proves the leg blind; null otherwise.
  String? note(Iterable<StatsReport> stats, DateTime now) {
    if (_fired) return null;
    num packets = 0;
    num decoded = 0;
    num frames = 0;
    num audio = 0;
    var bytesIn = 0;
    for (final r in stats) {
      final v = r.values;
      if (r.type == 'candidate-pair') {
        final b = v['bytesReceived'];
        if (b is! num) continue;
        final before = _pairBytes[r.id];
        // A pair re-made under the same id restarts its counter: count it whole.
        bytesIn += (before == null || b < before ? b : b - before).toInt();
        _pairBytes[r.id] = b;
        continue;
      }
      final kind = v['kind'] ?? v['mediaType'];
      if (r.type != 'inbound-rtp') continue;
      if (kind == 'audio') {
        // A DM share leg may carry the share's sound beside a still picture.
        audio += _num(v['bytesReceived']) + _num(v['headerBytesReceived']);
        continue;
      }
      if (kind != 'video') continue;
      packets += _num(v['packetsReceived']);
      decoded += _num(v['framesDecoded']);
      frames += _num(v['framesReceived']);
    }

    // Any change counts as movement: a sum that fell belongs to a re-made
    // receiver, never to a blind one.
    final packetsRose = _packets == null ? packets > 0 : packets != _packets;
    final decodedRose = _decoded == null ? decoded > 0 : decoded != _decoded;
    final framesIn = _frames == null || frames < _frames! ? frames : frames - _frames!;
    final audioIn = _audio == null || audio < _audio! ? audio : audio - _audio!;
    final unread = bytesIn - audioIn.toInt();
    _packets = packets;
    _decoded = decoded;
    _frames = frames;
    _audio = audio;

    // Each sign is a RATE: it must fill its count within one [after] window
    // (begun at the last movement or the last window), or the window starts
    // over. A still share's RTCP adds up to any count given minutes.
    if (packetsRose || _packetsMovedAt == null) {
      _packetsMovedAt = now;
      _unreadBytes = 0;
    } else {
      if (unread > 0) _unreadBytes += unread;
      if (now.difference(_packetsMovedAt!) >= after) {
        if (_unreadBytes >= minBytes) {
          _fired = true;
          return '${_unreadBytes ~/ 1024} KiB arrived in '
              '${now.difference(_packetsMovedAt!).inSeconds}s, no video packet read';
        }
        _packetsMovedAt = now;
        _unreadBytes = 0;
      }
    }
    if (decodedRose || _decodedMovedAt == null) {
      _decodedMovedAt = now;
      _undecodedFrames = 0;
    } else {
      _undecodedFrames += framesIn;
      if (now.difference(_decodedMovedAt!) >= after) {
        if (_undecodedFrames >= minFrames) {
          _fired = true;
          return '$_undecodedFrames frame(s) arrived in '
              '${now.difference(_decodedMovedAt!).inSeconds}s, none decoded';
        }
        _decodedMovedAt = now;
        _undecodedFrames = 0;
      }
    }
    return null;
  }

  static num _num(Object? v) => v is num ? v : 0;
}
