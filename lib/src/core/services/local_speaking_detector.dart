import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/input_gate.dart';

/// Are WE talking right now? Read from the native capture post-processor,
/// shared by DM calls and voice channels so the two cannot drift apart.
///
/// Not getStats (issue #37): `audioLevel` is only specified on `media-source`
/// and `inbound-rtp`, and desktop reports no outgoing level at all, so the
/// local indicator was permanently dark on Windows. Remote detection still
/// uses getStats; only the local side moved here.
///
/// Not the `record` package either: it opens a SECOND handle on the mic, and
/// `record_linux` shells out to `parecord`, which PipeWire systems lack.
class LocalSpeakingDetector {
  /// Speech floor in dBFS against the capture RMS, measured before the voice
  /// chain (so before noise suppression). -45 sits below conversational
  /// speech and above room tone; while the chain's noise suppression runs its
  /// voice probability decides and the floor only rules out a quiet mic.
  static const double speakingFloorDb = -45.0;

  /// Voice probability (the chain's noise suppressor reports it) at which a
  /// frame counts as speech.
  static const double vadSpeechProb = 0.6;

  /// Below this the reading is "no meter", not silence: the native default is
  /// -100, so a plugin predating `getCaptureLevel` is not read as a quiet mic.
  static const double _noMeterDb = -99.0;

  LocalSpeakingDetector({
    Future<Map<String, dynamic>> Function()? read,
    bool Function()? gateOn,
  })  : _read = read ?? Helper.getCaptureLevel,
        gateOn = gateOn ?? (() => InputGate.enabled);

  final Future<Map<String, dynamic>> Function() _read;

  /// Whether the input threshold is on (#160).
  final bool Function() gateOn;

  bool _speaking = false;
  bool _sawMeter = false;
  double? _levelDb;
  double? _lastRawDb;

  /// Our capture level in dBFS from the last live reading, measured before
  /// the voice chain; null while muted or while no live meter reads.
  double? get levelDb => _levelDb;

  /// True once the native meter has produced a real reading. Until then
  /// callers should assume nothing: the plugin may be an older build.
  bool get hasMeter => _sawMeter;

  /// Polls the capture level once. [muted] short-circuits: the processor
  /// deliberately keeps metering while muted, so the value would otherwise
  /// flicker behind a muted button.
  Future<bool> poll({required bool muted}) async {
    if (muted) {
      _speaking = false;
      _levelDb = null;
      _lastRawDb = null;
      return false;
    }
    final Map<String, dynamic> level;
    try {
      level = await _read();
    } catch (_) {
      return _speaking;
    }
    final levelDb = (level['levelDb'] as num?)?.toDouble();
    final previous = _lastRawDb;
    _lastRawDb = levelDb;
    if (levelDb == null || levelDb <= _noMeterDb) {
      // No meter yet: hold the last state rather than asserting silence.
      _levelDb = null;
      return _speaking;
    }
    // The native peak-hold moves on every 10 ms frame it processes, so a
    // reading equal to the previous poll's is a FROZEN meter: the capture
    // stopped (alone in a room, the last peer just left) and the value is
    // whatever it was then, possibly mid-word. The first reading of a session
    // is unproven for the same reason: the meter is process-global.
    if (previous == null || levelDb == previous) {
      _speaking = false;
      _levelDb = null;
      return false;
    }
    _sawMeter = true;
    _levelDb = levelDb;

    // With the input threshold on, we speak exactly when the gate lets the
    // mic through (#160): the glow then shows what the others hear.
    final gateOpen = level['gateOpen'];
    if (gateOn() && gateOpen is bool) {
      _speaking = gateOpen;
      return _speaking;
    }

    // Prefer the chain's voice probability: it beats a level threshold on
    // steady noise. -1 = none (noise suppression off or not running).
    final vad = (level['vad'] as num?)?.toDouble() ?? -1.0;
    _speaking = vad >= 0.0
        ? vad >= vadSpeechProb && levelDb > speakingFloorDb
        : levelDb > speakingFloorDb;
    return _speaking;
  }

  void reset() {
    _speaking = false;
    _levelDb = null;
    _lastRawDb = null;
  }
}
