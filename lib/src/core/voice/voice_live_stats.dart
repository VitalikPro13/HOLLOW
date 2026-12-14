/// One reading of the running voice chain: the `voice` map `getCaptureLevel`
/// carries (CALL_AUDIO_CHAIN_V2 SEAM 3). Every field is null when the map
/// lacks it or holds the wrong type, so a build whose port reports less shows
/// less, never a made-up number.
class VoiceLiveStats {
  /// "dpdfnet", "rnnoise" or "off".
  final String? engine;

  /// "none", "narrowband", "slow", "error" or "few_cores".
  final String? fallback;
  final double? nsMs;
  final double? vad;
  final double? inputDb;
  final double? outputDb;
  final double? levelerDb;
  final double? upwardDb;
  final double? compGrDb;
  final double? limiterGrDb;
  final double? deessGrDb;
  final double? delayMs;
  final int? frames;

  const VoiceLiveStats({
    this.engine,
    this.fallback,
    this.nsMs,
    this.vad,
    this.inputDb,
    this.outputDb,
    this.levelerDb,
    this.upwardDb,
    this.compGrDb,
    this.limiterGrDb,
    this.deessGrDb,
    this.delayMs,
    this.frames,
  });

  /// The `voice` map of a `getCaptureLevel` answer; null when there is none.
  static VoiceLiveStats? fromCaptureLevel(Map<String, dynamic> level) {
    final v = level['voice'];
    if (v is! Map) return null;
    String? str(String k) => v[k] is String ? v[k] as String : null;
    double? dbl(String k) {
      final x = v[k];
      return x is num && x.isFinite ? x.toDouble() : null;
    }

    final f = v['frames'];
    return VoiceLiveStats(
      engine: str('engine'),
      fallback: str('fallback'),
      nsMs: dbl('nsMs'),
      vad: dbl('vad'),
      inputDb: dbl('inputDb'),
      outputDb: dbl('outputDb'),
      levelerDb: dbl('levelerDb'),
      upwardDb: dbl('upwardDb'),
      compGrDb: dbl('compGrDb'),
      limiterGrDb: dbl('limiterGrDb'),
      deessGrDb: dbl('deessGrDb'),
      delayMs: dbl('delayMs'),
      frames: f is num && f.isFinite ? f.toInt() : null,
    );
  }
}
