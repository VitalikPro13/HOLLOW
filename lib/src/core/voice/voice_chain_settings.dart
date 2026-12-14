import 'dart:convert';
import 'dart:math' as math;

/// The call voice chain's settings (CALL_AUDIO_CHAIN_V2 SEAM 1): one
/// versioned JSON value, mirrored field for field by `hollow_voice`'s serde
/// struct. Reading tolerates missing and unknown fields and clamps every
/// number to the range Rust clamps it to, so a value from a newer or older
/// build still loads; `rust/hollow_voice/tests/settings_vectors.json` pins
/// both sides to the same answers.
///
/// Per DEVICE: mics differ, so this never syncs to siblings or profiles.

/// The schema version this build writes.
const int kVoiceChainVersion = 1;

/// The Default preset's speech level (the leveler target, dBFS); the one
/// number to move if the output loudness is retuned (Rust's default too).
const double kDefaultLevelerTargetDb = -18.0;

/// What the Customize page names the current values. [custom] is anything
/// that matches no named preset.
enum VoicePreset {
  defaults('default', 'Default'),
  natural('natural', 'Natural'),
  broadcast('broadcast', 'Broadcast'),
  custom('custom', 'Custom');

  final String wire;
  final String label;
  const VoicePreset(this.wire, this.label);

  static VoicePreset fromWire(Object? v) => VoicePreset.values.firstWhere(
        (p) => p.wire == v,
        orElse: () => VoicePreset.custom,
      );
}

/// Noise suppression engine. [auto] = DPDFNet, RNNoise on narrowband input,
/// slow devices or ones with 4 or fewer CPU threads (Rust decides).
enum NsEngine {
  auto('auto', 'Automatic'),
  dpdfnet('dpdfnet', 'DPDFNet'),
  rnnoise('rnnoise', 'RNNoise');

  final String wire;
  final String label;
  const NsEngine(this.wire, this.label);

  static NsEngine fromWire(Object? v) => NsEngine.values.firstWhere(
        (e) => e.wire == v,
        orElse: () => NsEngine.auto,
      );
}

/// Filter shape of one EQ band.
enum EqKind {
  lowShelf('low_shelf', 'Low shelf'),
  peak('peak', 'Peak'),
  highShelf('high_shelf', 'High shelf');

  final String wire;
  final String label;
  const EqKind(this.wire, this.label);

  /// Null for a kind this build does not know: the band is dropped.
  static EqKind? fromWire(Object? v) {
    for (final k in EqKind.values) {
      if (k.wire == v) return k;
    }
    return null;
  }
}

/// A closed range a number is clamped into, as Rust clamps it.
class VoiceRange {
  final double min;
  final double max;
  const VoiceRange(this.min, this.max);

  double clamp(double v) => v.clamp(min, max).toDouble();
}

/// Every clamp, in one place (Rust's twin is `hollow_voice::settings`).
abstract final class VoiceRanges {
  static const gainDb = VoiceRange(-20, 20);
  static const nsStrength = VoiceRange(0, 1);
  static const keepLoud = VoiceRange(0, 1);
  static const hpfHz = <int>[60, 80, 100, 120, 150];
  static const eqMaxBands = 8;
  static const eqHz = VoiceRange(20, 20000);
  static const eqGainDb = VoiceRange(-12, 12);
  static const eqQ = VoiceRange(0.1, 10);
  static const deessAmount = VoiceRange(0, 1);
  static const levelerTargetDb = VoiceRange(-30, -6);
  static const levelerMaxBoostDb = VoiceRange(0, 24);
  static const levelerMaxCutDb = VoiceRange(0, 24);
  static const levelerRateDbS = VoiceRange(0.5, 10);
  static const upwardThresholdDb = VoiceRange(-60, -10);
  static const upwardRatio = VoiceRange(0.3, 1);
  static const upwardKneeDb = VoiceRange(0, 20);
  static const upwardAttackMs = VoiceRange(1, 100);
  static const upwardReleaseMs = VoiceRange(10, 1000);
  static const upwardFloorDb = VoiceRange(-90, -20);
  static const compThresholdDb = VoiceRange(-40, 0);
  static const compRatio = VoiceRange(1, 10);
  static const compAttackMs = VoiceRange(0.5, 100);
  static const compReleaseMs = VoiceRange(10, 1000);
  static const compMakeupDb = VoiceRange(0, 24);
  static const limiterCeilingDb = VoiceRange(-6, 0);
  static const limiterReleaseMs = VoiceRange(10, 500);

  /// The allowed high-pass corner nearest [hz] (ties go down).
  static int snapHpf(num hz) {
    var best = hpfHz.first;
    for (final h in hpfHz) {
      if ((h - hz).abs() < (best - hz).abs()) best = h;
    }
    return best;
  }
}

// Tolerant readers: a missing or mistyped field takes its default.
Map<String, dynamic> _obj(Object? v) =>
    v is Map ? v.map((k, x) => MapEntry(k.toString(), x)) : const {};
bool _bool(Object? v, bool d) => v is bool ? v : d;
double _num(Object? v, double d, VoiceRange r) =>
    r.clamp(v is num && v.isFinite ? v.toDouble() : d);
double? _numOrNull(Object? v, double? d, VoiceRange r) {
  if (v == null) return null;
  if (v is num && v.isFinite) return r.clamp(v.toDouble());
  return d;
}

bool _near(double a, double b) => (a - b).abs() < 1e-6;
bool _nearOrNull(double? a, double? b) =>
    a == null || b == null ? a == b : _near(a, b);

class NsSettings {
  final bool on;
  final NsEngine engine;

  /// 0..1: how much of the noise goes (an attenuation limit).
  final double strength;

  /// 0..1: how much of the original comes back in loud stretches right after
  /// speech that the engine would cut (a laugh, a shout); 0 = off.
  final double keepLoud;

  const NsSettings({
    this.on = true,
    this.engine = NsEngine.auto,
    this.strength = 1.0,
    this.keepLoud = 0.0,
  });

  /// Whether the "Keep laughter" switch is on.
  bool get keepsLaughter => keepLoud > 0;

  factory NsSettings.fromJson(Object? json, NsSettings d) {
    final m = _obj(json);
    return NsSettings(
      on: _bool(m['on'], d.on),
      engine: m.containsKey('engine') ? NsEngine.fromWire(m['engine']) : d.engine,
      strength: _num(m['strength'], d.strength, VoiceRanges.nsStrength),
      keepLoud: _num(m['keep_loud'], d.keepLoud, VoiceRanges.keepLoud),
    );
  }

  Map<String, dynamic> toJson() => {
        'on': on,
        'engine': engine.wire,
        'strength': strength,
        'keep_loud': keepLoud,
      };

  NsSettings copyWith({
    bool? on,
    NsEngine? engine,
    double? strength,
    double? keepLoud,
  }) =>
      NsSettings(
        on: on ?? this.on,
        engine: engine ?? this.engine,
        strength: VoiceRanges.nsStrength.clamp(strength ?? this.strength),
        keepLoud: VoiceRanges.keepLoud.clamp(keepLoud ?? this.keepLoud),
      );

  bool sameAs(NsSettings o) =>
      on == o.on &&
      engine == o.engine &&
      _near(strength, o.strength) &&
      _near(keepLoud, o.keepLoud);
}

/// What the "Keep laughter" switch sets `keep_loud` to.
const double kKeepLaughterAmount = 0.25;

class HpfSettings {
  final bool on;
  final int hz;

  const HpfSettings({this.on = true, this.hz = 80});

  factory HpfSettings.fromJson(Object? json, HpfSettings d) {
    final m = _obj(json);
    final hz = m['hz'];
    return HpfSettings(
      on: _bool(m['on'], d.on),
      hz: hz is num && hz.isFinite ? VoiceRanges.snapHpf(hz) : d.hz,
    );
  }

  Map<String, dynamic> toJson() => {'on': on, 'hz': hz};

  HpfSettings copyWith({bool? on, int? hz}) => HpfSettings(
        on: on ?? this.on,
        hz: VoiceRanges.snapHpf(hz ?? this.hz),
      );

  bool sameAs(HpfSettings o) => on == o.on && hz == o.hz;
}

class EqBand {
  final EqKind kind;
  final double hz;
  final double gainDb;
  final double q;

  const EqBand({required this.kind, required this.hz, required this.gainDb, required this.q});

  /// Null when the band names a kind this build does not know; a band that
  /// names none is a peak.
  static EqBand? fromJson(Object? json) {
    final m = _obj(json);
    final kind =
        m.containsKey('kind') ? EqKind.fromWire(m['kind']) : EqKind.peak;
    if (kind == null) return null;
    return EqBand(
      kind: kind,
      hz: _num(m['hz'], 1000, VoiceRanges.eqHz),
      gainDb: _num(m['gain_db'], 0, VoiceRanges.eqGainDb),
      q: _num(m['q'], 1, VoiceRanges.eqQ),
    );
  }

  Map<String, dynamic> toJson() =>
      {'kind': kind.wire, 'hz': hz, 'gain_db': gainDb, 'q': q};

  EqBand copyWith({EqKind? kind, double? hz, double? gainDb, double? q}) => EqBand(
        kind: kind ?? this.kind,
        hz: VoiceRanges.eqHz.clamp(hz ?? this.hz),
        gainDb: VoiceRanges.eqGainDb.clamp(gainDb ?? this.gainDb),
        q: VoiceRanges.eqQ.clamp(q ?? this.q),
      );

  bool sameAs(EqBand o) =>
      kind == o.kind && _near(hz, o.hz) && _near(gainDb, o.gainDb) && _near(q, o.q);
}

/// Named EQ curves. Not a field of its own: the curve is named by matching
/// the bands ([EqSettings.curve]).
enum EqCurve {
  flat('Flat'),
  gentle('Gentle'),
  studio('Studio'),
  warm('Warm'),
  bright('Bright'),
  custom('Custom');

  final String label;
  const EqCurve(this.label);

  /// The bands of a named curve; empty for [flat] and [custom].
  List<EqBand> get bands => switch (this) {
        EqCurve.gentle => kGentleEqBands,
        EqCurve.studio => kStudioEqBands,
        EqCurve.warm => kWarmEqBands,
        EqCurve.bright => kBrightEqBands,
        EqCurve.flat || EqCurve.custom => const [],
      };
}

/// Studio's shape at about half its gains: Broadcast's curve, and where the
/// EQ starts when it is turned on (Rust's `gentle_bands`).
const List<EqBand> kGentleEqBands = [
  EqBand(kind: EqKind.lowShelf, hz: 110, gainDb: 2.0, q: 0.7071),
  EqBand(kind: EqKind.peak, hz: 291, gainDb: -1.5, q: 1.5),
  EqBand(kind: EqKind.peak, hz: 3000, gainDb: 1.5, q: 1.5),
  EqBand(kind: EqKind.peak, hz: 7005, gainDb: 2.0, q: 2.0),
  EqBand(kind: EqKind.peak, hz: 12000, gainDb: 1.5, q: 2.0),
];

/// The 0.15 chain's static EQ, kept exactly ("Studio"), from the capture
/// processor's `SetupFilters` (the shelf's slope S = 1 is Q 0.7071).
const List<EqBand> kStudioEqBands = [
  EqBand(kind: EqKind.lowShelf, hz: 110, gainDb: 6.0, q: 0.7071),
  EqBand(kind: EqKind.peak, hz: 291, gainDb: -3.0, q: 1.5),
  EqBand(kind: EqKind.peak, hz: 3000, gainDb: 2.0, q: 1.5),
  EqBand(kind: EqKind.peak, hz: 7005, gainDb: 3.5, q: 2.0),
  EqBand(kind: EqKind.peak, hz: 12000, gainDb: 1.5, q: 2.0),
];

/// More body, softer top.
const List<EqBand> kWarmEqBands = [
  EqBand(kind: EqKind.lowShelf, hz: 150, gainDb: 4.0, q: 0.7071),
  EqBand(kind: EqKind.peak, hz: 400, gainDb: 1.0, q: 1.0),
  EqBand(kind: EqKind.peak, hz: 3000, gainDb: 1.0, q: 1.5),
  EqBand(kind: EqKind.highShelf, hz: 8000, gainDb: -2.0, q: 0.7071),
];

/// Less low end, more presence and air.
const List<EqBand> kBrightEqBands = [
  EqBand(kind: EqKind.lowShelf, hz: 110, gainDb: 2.0, q: 0.7071),
  EqBand(kind: EqKind.peak, hz: 291, gainDb: -3.0, q: 1.5),
  EqBand(kind: EqKind.peak, hz: 3000, gainDb: 3.0, q: 1.5),
  EqBand(kind: EqKind.highShelf, hz: 8000, gainDb: 4.0, q: 0.7071),
];

class EqSettings {
  final bool on;
  final List<EqBand> bands;

  /// Off in the Default preset, as Rust's default.
  const EqSettings({this.on = false, this.bands = kGentleEqBands});

  factory EqSettings.fromJson(Object? json, EqSettings d) {
    final m = _obj(json);
    final raw = m['bands'];
    final List<EqBand> bands;
    if (raw is List) {
      bands = [
        for (final b in raw) ?EqBand.fromJson(b),
      ].take(VoiceRanges.eqMaxBands).toList(growable: false);
    } else {
      bands = d.bands;
    }
    return EqSettings(on: _bool(m['on'], d.on), bands: bands);
  }

  Map<String, dynamic> toJson() =>
      {'on': on, 'bands': [for (final b in bands) b.toJson()]};

  EqSettings copyWith({bool? on, List<EqBand>? bands}) => EqSettings(
        on: on ?? this.on,
        bands: List.unmodifiable(
            (bands ?? this.bands).take(VoiceRanges.eqMaxBands)),
      );

  /// The named curve these bands are, else [EqCurve.custom].
  EqCurve get curve {
    for (final c in EqCurve.values) {
      if (c == EqCurve.custom) continue;
      if (_sameBands(bands, c.bands)) return c;
    }
    return EqCurve.custom;
  }

  bool sameAs(EqSettings o) => on == o.on && _sameBands(bands, o.bands);

  static bool _sameBands(List<EqBand> a, List<EqBand> b) {
    if (a.length != b.length) return false;
    for (var i = 0; i < a.length; i++) {
      if (!a[i].sameAs(b[i])) return false;
    }
    return true;
  }
}

class DeessSettings {
  final bool on;
  final double amount;

  /// Off in the Default preset, as Rust's default.
  const DeessSettings({this.on = false, this.amount = 0.15});

  factory DeessSettings.fromJson(Object? json, DeessSettings d) {
    final m = _obj(json);
    return DeessSettings(
      on: _bool(m['on'], d.on),
      amount: _num(m['amount'], d.amount, VoiceRanges.deessAmount),
    );
  }

  Map<String, dynamic> toJson() => {'on': on, 'amount': amount};

  DeessSettings copyWith({bool? on, double? amount}) => DeessSettings(
        on: on ?? this.on,
        amount: VoiceRanges.deessAmount.clamp(amount ?? this.amount),
      );

  bool sameAs(DeessSettings o) => on == o.on && _near(amount, o.amount);
}

class LevelerSettings {
  final bool on;
  final double targetDb;
  final double maxBoostDb;
  final double maxCutDb;
  final double rateDbS;

  const LevelerSettings({
    this.on = true,
    this.targetDb = kDefaultLevelerTargetDb,
    this.maxBoostDb = 12.0,
    this.maxCutDb = 12.0,
    this.rateDbS = 2.0,
  });

  factory LevelerSettings.fromJson(Object? json, LevelerSettings d) {
    final m = _obj(json);
    return LevelerSettings(
      on: _bool(m['on'], d.on),
      targetDb: _num(m['target_db'], d.targetDb, VoiceRanges.levelerTargetDb),
      maxBoostDb: _num(m['max_boost_db'], d.maxBoostDb, VoiceRanges.levelerMaxBoostDb),
      maxCutDb: _num(m['max_cut_db'], d.maxCutDb, VoiceRanges.levelerMaxCutDb),
      rateDbS: _num(m['rate_db_s'], d.rateDbS, VoiceRanges.levelerRateDbS),
    );
  }

  Map<String, dynamic> toJson() => {
        'on': on,
        'target_db': targetDb,
        'max_boost_db': maxBoostDb,
        'max_cut_db': maxCutDb,
        'rate_db_s': rateDbS,
      };

  LevelerSettings copyWith({
    bool? on,
    double? targetDb,
    double? maxBoostDb,
    double? maxCutDb,
    double? rateDbS,
  }) =>
      LevelerSettings(
        on: on ?? this.on,
        targetDb: VoiceRanges.levelerTargetDb.clamp(targetDb ?? this.targetDb),
        maxBoostDb: VoiceRanges.levelerMaxBoostDb.clamp(maxBoostDb ?? this.maxBoostDb),
        maxCutDb: VoiceRanges.levelerMaxCutDb.clamp(maxCutDb ?? this.maxCutDb),
        rateDbS: VoiceRanges.levelerRateDbS.clamp(rateDbS ?? this.rateDbS),
      );

  bool sameAs(LevelerSettings o) =>
      on == o.on &&
      _near(targetDb, o.targetDb) &&
      _near(maxBoostDb, o.maxBoostDb) &&
      _near(maxCutDb, o.maxCutDb) &&
      _near(rateDbS, o.rateDbS);
}

class UpwardSettings {
  final bool on;
  final double thresholdDb;
  final double ratio;
  final double kneeDb;
  final double attackMs;
  final double releaseMs;

  /// Null = automatic, (threshold - 60) / 2.
  final double? floorDb;

  const UpwardSettings({
    this.on = true,
    this.thresholdDb = -29.0,
    this.ratio = 0.7,
    this.kneeDb = 10.0,
    this.attackMs = 10.0,
    this.releaseMs = 100.0,
    this.floorDb,
  });

  /// The floor the chain uses when [floorDb] is automatic.
  double get effectiveFloorDb => floorDb ?? (thresholdDb - 60) / 2;

  factory UpwardSettings.fromJson(Object? json, UpwardSettings d) {
    final m = _obj(json);
    return UpwardSettings(
      on: _bool(m['on'], d.on),
      thresholdDb: _num(m['threshold_db'], d.thresholdDb, VoiceRanges.upwardThresholdDb),
      ratio: _num(m['ratio'], d.ratio, VoiceRanges.upwardRatio),
      kneeDb: _num(m['knee_db'], d.kneeDb, VoiceRanges.upwardKneeDb),
      attackMs: _num(m['attack_ms'], d.attackMs, VoiceRanges.upwardAttackMs),
      releaseMs: _num(m['release_ms'], d.releaseMs, VoiceRanges.upwardReleaseMs),
      floorDb: m.containsKey('floor_db')
          ? _numOrNull(m['floor_db'], d.floorDb, VoiceRanges.upwardFloorDb)
          : d.floorDb,
    );
  }

  Map<String, dynamic> toJson() => {
        'on': on,
        'threshold_db': thresholdDb,
        'ratio': ratio,
        'knee_db': kneeDb,
        'attack_ms': attackMs,
        'release_ms': releaseMs,
        'floor_db': floorDb,
      };

  /// [autoFloor] true sets the floor back to automatic.
  UpwardSettings copyWith({
    bool? on,
    double? thresholdDb,
    double? ratio,
    double? kneeDb,
    double? attackMs,
    double? releaseMs,
    double? floorDb,
    bool autoFloor = false,
  }) =>
      UpwardSettings(
        on: on ?? this.on,
        thresholdDb: VoiceRanges.upwardThresholdDb.clamp(thresholdDb ?? this.thresholdDb),
        ratio: VoiceRanges.upwardRatio.clamp(ratio ?? this.ratio),
        kneeDb: VoiceRanges.upwardKneeDb.clamp(kneeDb ?? this.kneeDb),
        attackMs: VoiceRanges.upwardAttackMs.clamp(attackMs ?? this.attackMs),
        releaseMs: VoiceRanges.upwardReleaseMs.clamp(releaseMs ?? this.releaseMs),
        floorDb: autoFloor
            ? null
            : (floorDb ?? this.floorDb) == null
                ? null
                : VoiceRanges.upwardFloorDb.clamp(floorDb ?? this.floorDb!),
      );

  bool sameAs(UpwardSettings o) =>
      on == o.on &&
      _near(thresholdDb, o.thresholdDb) &&
      _near(ratio, o.ratio) &&
      _near(kneeDb, o.kneeDb) &&
      _near(attackMs, o.attackMs) &&
      _near(releaseMs, o.releaseMs) &&
      _nearOrNull(floorDb, o.floorDb);
}

class CompSettings {
  final bool on;
  final double thresholdDb;
  final double ratio;
  final double attackMs;
  final double releaseMs;

  /// Null = automatic makeup.
  final double? makeupDb;

  const CompSettings({
    this.on = true,
    this.thresholdDb = -12.0,
    this.ratio = 2.5,
    this.attackMs = 6.0,
    this.releaseMs = 120.0,
    this.makeupDb = 0.0,
  });

  factory CompSettings.fromJson(Object? json, CompSettings d) {
    final m = _obj(json);
    return CompSettings(
      on: _bool(m['on'], d.on),
      thresholdDb: _num(m['threshold_db'], d.thresholdDb, VoiceRanges.compThresholdDb),
      ratio: _num(m['ratio'], d.ratio, VoiceRanges.compRatio),
      attackMs: _num(m['attack_ms'], d.attackMs, VoiceRanges.compAttackMs),
      releaseMs: _num(m['release_ms'], d.releaseMs, VoiceRanges.compReleaseMs),
      makeupDb: m.containsKey('makeup_db')
          ? _numOrNull(m['makeup_db'], d.makeupDb, VoiceRanges.compMakeupDb)
          : d.makeupDb,
    );
  }

  Map<String, dynamic> toJson() => {
        'on': on,
        'threshold_db': thresholdDb,
        'ratio': ratio,
        'attack_ms': attackMs,
        'release_ms': releaseMs,
        'makeup_db': makeupDb,
      };

  /// [autoMakeup] true sets the makeup back to automatic.
  CompSettings copyWith({
    bool? on,
    double? thresholdDb,
    double? ratio,
    double? attackMs,
    double? releaseMs,
    double? makeupDb,
    bool autoMakeup = false,
  }) =>
      CompSettings(
        on: on ?? this.on,
        thresholdDb: VoiceRanges.compThresholdDb.clamp(thresholdDb ?? this.thresholdDb),
        ratio: VoiceRanges.compRatio.clamp(ratio ?? this.ratio),
        attackMs: VoiceRanges.compAttackMs.clamp(attackMs ?? this.attackMs),
        releaseMs: VoiceRanges.compReleaseMs.clamp(releaseMs ?? this.releaseMs),
        makeupDb: autoMakeup
            ? null
            : (makeupDb ?? this.makeupDb) == null
                ? null
                : VoiceRanges.compMakeupDb.clamp(makeupDb ?? this.makeupDb!),
      );

  bool sameAs(CompSettings o) =>
      on == o.on &&
      _near(thresholdDb, o.thresholdDb) &&
      _near(ratio, o.ratio) &&
      _near(attackMs, o.attackMs) &&
      _near(releaseMs, o.releaseMs) &&
      _nearOrNull(makeupDb, o.makeupDb);
}

class LimiterSettings {
  final bool on;
  final double ceilingDb;
  final double releaseMs;

  const LimiterSettings({this.on = true, this.ceilingDb = -1.0, this.releaseMs = 60.0});

  factory LimiterSettings.fromJson(Object? json, LimiterSettings d) {
    final m = _obj(json);
    return LimiterSettings(
      on: _bool(m['on'], d.on),
      ceilingDb: _num(m['ceiling_db'], d.ceilingDb, VoiceRanges.limiterCeilingDb),
      releaseMs: _num(m['release_ms'], d.releaseMs, VoiceRanges.limiterReleaseMs),
    );
  }

  Map<String, dynamic> toJson() =>
      {'on': on, 'ceiling_db': ceilingDb, 'release_ms': releaseMs};

  LimiterSettings copyWith({bool? on, double? ceilingDb, double? releaseMs}) =>
      LimiterSettings(
        on: on ?? this.on,
        ceilingDb: VoiceRanges.limiterCeilingDb.clamp(ceilingDb ?? this.ceilingDb),
        releaseMs: VoiceRanges.limiterReleaseMs.clamp(releaseMs ?? this.releaseMs),
      );

  bool sameAs(LimiterSettings o) =>
      on == o.on && _near(ceilingDb, o.ceilingDb) && _near(releaseMs, o.releaseMs);
}

/// The whole chain. Immutable; edits go through `copyWith` and the stage
/// `copyWith`s, which clamp.
class VoiceChainSettings {
  /// Which preset these values were last named. Rust ignores it.
  final VoicePreset preset;

  /// Manual trim before the chain. Sent as 0 while the leveler runs.
  final double gainDb;
  final NsSettings ns;
  final HpfSettings hpf;
  final EqSettings eq;
  final DeessSettings deess;
  final LevelerSettings leveler;
  final UpwardSettings upward;
  final CompSettings comp;
  final LimiterSettings limiter;

  const VoiceChainSettings({
    this.preset = VoicePreset.defaults,
    this.gainDb = 0.0,
    this.ns = const NsSettings(),
    this.hpf = const HpfSettings(),
    this.eq = const EqSettings(),
    this.deess = const DeessSettings(),
    this.leveler = const LevelerSettings(),
    this.upward = const UpwardSettings(),
    this.comp = const CompSettings(),
    this.limiter = const LimiterSettings(),
  });

  /// The seam's defaults, the Default preset.
  static const VoiceChainSettings defaults = VoiceChainSettings();

  /// Default without the upward compressor: noise suppression, the high-pass,
  /// automatic level and the compressor, so the voice keeps its own dynamics
  /// but not a quiet send level.
  static const VoiceChainSettings natural = VoiceChainSettings(
    preset: VoicePreset.natural,
    upward: UpwardSettings(on: false),
  );

  /// Default with the Gentle EQ, the de-esser and firmer compression, for a
  /// radio-like, even voice.
  static const VoiceChainSettings broadcast = VoiceChainSettings(
    preset: VoicePreset.broadcast,
    eq: EqSettings(on: true),
    deess: DeessSettings(on: true),
    leveler: LevelerSettings(targetDb: -17.0),
    upward: UpwardSettings(thresholdDb: -27.0, ratio: 0.6),
    comp: CompSettings(thresholdDb: -14.0, ratio: 3.5, attackMs: 5.0, releaseMs: 120.0),
  );

  /// The values of a named preset; [VoicePreset.custom] has none.
  static VoiceChainSettings? ofPreset(VoicePreset p) => switch (p) {
        VoicePreset.defaults => defaults,
        VoicePreset.natural => natural,
        VoicePreset.broadcast => broadcast,
        VoicePreset.custom => null,
      };

  /// Parses a value as Rust does: anything that is not a JSON object gives
  /// the defaults; missing fields take their defaults, unknown ones are
  /// ignored, numbers are clamped. The preset is named from the values, never
  /// taken from the text (Rust ignores it too).
  factory VoiceChainSettings.fromJsonString(String? raw) =>
      VoiceChainSettings.fromJson(_decode(raw));

  /// Reads this device's stored value. A stored NAMED preset follows that
  /// preset as this build defines it (its values, plus the stored gain), so a
  /// retuned Default reaches everyone on Default; only Custom keeps its
  /// stored values.
  factory VoiceChainSettings.fromStored(String? raw) {
    final json = _decode(raw);
    final parsed = VoiceChainSettings.fromJson(json);
    final named = json is Map ? VoicePreset.fromWire(json['preset']) : null;
    final values = named == null ? null : ofPreset(named);
    if (values == null) return parsed;
    return values.copyWith(gainDb: parsed.gainDb);
  }

  static Object? _decode(String? raw) {
    if (raw == null || raw.isEmpty) return null;
    try {
      return jsonDecode(raw);
    } on FormatException {
      return null;
    }
  }

  factory VoiceChainSettings.fromJson(Object? json) {
    const d = defaults;
    final m = _obj(json);
    final s = VoiceChainSettings(
      gainDb: _num(m['gain_db'], d.gainDb, VoiceRanges.gainDb),
      ns: NsSettings.fromJson(m['ns'], d.ns),
      hpf: HpfSettings.fromJson(m['hpf'], d.hpf),
      eq: EqSettings.fromJson(m['eq'], d.eq),
      deess: DeessSettings.fromJson(m['deess'], d.deess),
      leveler: LevelerSettings.fromJson(m['leveler'], d.leveler),
      upward: UpwardSettings.fromJson(m['upward'], d.upward),
      comp: CompSettings.fromJson(m['comp'], d.comp),
      limiter: LimiterSettings.fromJson(m['limiter'], d.limiter),
    );
    return s.copyWith(preset: s.matchingPreset());
  }

  /// The stored form: exactly what was set.
  Map<String, dynamic> toJson() => {
        'v': kVoiceChainVersion,
        'preset': preset.wire,
        'gain_db': gainDb,
        'ns': ns.toJson(),
        'hpf': hpf.toJson(),
        'eq': eq.toJson(),
        'deess': deess.toJson(),
        'leveler': leveler.toJson(),
        'upward': upward.toJson(),
        'comp': comp.toJson(),
        'limiter': limiter.toJson(),
      };

  String toJsonString() => jsonEncode(toJson());

  /// What `setVoiceChain` sends: the stored form, with the manual gain at 0
  /// while the leveler sets the level.
  String toNativeJson() {
    final m = toJson();
    if (leveler.on) m['gain_db'] = 0.0;
    return jsonEncode(m);
  }

  /// Voice enhancement in the simple view: the EQ, de-esser and the two
  /// compressors. The limiter is a safety and stays out of it.
  bool get enhancementOn => eq.on || deess.on || upward.on || comp.on;

  /// Turns the enhancement stages off together, or back on as the Default
  /// preset has them (both compressors; the EQ and de-esser only if Default
  /// uses them), so off then on lands on Default again.
  VoiceChainSettings withEnhancement(bool on) => edit((s) => s.copyWith(
        eq: s.eq.copyWith(on: on && defaults.eq.on),
        deess: s.deess.copyWith(on: on && defaults.deess.on),
        upward: s.upward.copyWith(on: on),
        comp: s.comp.copyWith(on: on),
      ));

  /// Applies [change] and names the result: the preset it equals, else
  /// Custom.
  VoiceChainSettings edit(VoiceChainSettings Function(VoiceChainSettings) change) {
    final next = change(this);
    return next.copyWith(preset: next.matchingPreset());
  }

  /// The named preset with exactly these values, else [VoicePreset.custom].
  /// The manual gain is the mic's trim, not part of any preset.
  VoicePreset matchingPreset() {
    for (final p in VoicePreset.values) {
      final v = ofPreset(p);
      if (v != null && sameStages(v)) return p;
    }
    return VoicePreset.custom;
  }

  /// Whether every stage is set alike (the preset name and gain aside).
  bool sameStages(VoiceChainSettings o) =>
      leveler.sameAs(o.leveler) &&
      ns.sameAs(o.ns) &&
      hpf.sameAs(o.hpf) &&
      eq.sameAs(o.eq) &&
      deess.sameAs(o.deess) &&
      upward.sameAs(o.upward) &&
      comp.sameAs(o.comp) &&
      limiter.sameAs(o.limiter);

  VoiceChainSettings copyWith({
    VoicePreset? preset,
    double? gainDb,
    NsSettings? ns,
    HpfSettings? hpf,
    EqSettings? eq,
    DeessSettings? deess,
    LevelerSettings? leveler,
    UpwardSettings? upward,
    CompSettings? comp,
    LimiterSettings? limiter,
  }) =>
      VoiceChainSettings(
        preset: preset ?? this.preset,
        gainDb: VoiceRanges.gainDb.clamp(gainDb ?? this.gainDb),
        ns: ns ?? this.ns,
        hpf: hpf ?? this.hpf,
        eq: eq ?? this.eq,
        deess: deess ?? this.deess,
        leveler: leveler ?? this.leveler,
        upward: upward ?? this.upward,
        comp: comp ?? this.comp,
        limiter: limiter ?? this.limiter,
      );

  @override
  bool operator ==(Object other) =>
      other is VoiceChainSettings &&
      other.preset == preset &&
      _near(other.gainDb, gainDb) &&
      sameStages(other);

  @override
  int get hashCode => Object.hash(preset, ns.on, eq.bands.length, leveler.on);
}

/// The settings people had before chain v2 (stored under the old keys), and
/// what they become. Run once, when no `voice_chain` value exists yet.
///
/// - noise suppression off stays off; every engine (RNNoise, DFN3) becomes
///   Automatic, since DFN3 is gone and RNNoise was only the old default;
/// - voice enhancement off turns the EQ, de-esser and both compressors off;
/// - automatic level was the old Dynamic mode and only ran with enhancement
///   on, so it is on only when both were;
/// - the manual gain (a linear multiplier, 1.0 = unity) becomes dB;
/// - the old enhancement strength (the makeup gain, 12 dB at 100%, used only
///   with enhancement on and automatic level off) moves into the gain as its
///   distance from the 30% default: gain_db = 20 log10(gain) +
///   12 (strength - 30) / 100.
VoiceChainSettings migrateLegacyVoiceSettings({
  String? noiseSuppressAi,
  String? noiseSuppressEngine,
  String? voiceEnhance,
  String? voiceEnhanceDynamic,
  String? voiceEnhanceStrength,
  String? micGain,
}) {
  // Each old key defaulted to on when absent.
  bool flag(String? v, bool d) => v == null || v.isEmpty ? d : v != 'false';
  final nsOn = flag(noiseSuppressAi, true);
  final enhance = flag(voiceEnhance, true);
  final dynMode = flag(voiceEnhanceDynamic, true);
  final linear = double.tryParse(micGain ?? '');
  var gainDb = linear == null || !linear.isFinite || linear <= 0
      ? 0.0
      : 20 * math.log(linear) / math.ln10;
  // The old strength was the compressor's makeup (12 dB at 100%), heard only
  // with enhancement on and automatic level off; its distance from the 30%
  // default moves into the gain so the voice stays about as loud.
  final strength = double.tryParse(voiceEnhanceStrength ?? '');
  if (enhance && !dynMode && strength != null && strength.isFinite) {
    gainDb += 12 * (strength.clamp(0, 150) - 30) / 100;
  }
  var s = VoiceChainSettings.defaults.copyWith(
    ns: VoiceChainSettings.defaults.ns.copyWith(on: nsOn, engine: NsEngine.auto),
    gainDb: gainDb,
  );
  if (!enhance) s = s.withEnhancement(false);
  s = s.copyWith(leveler: s.leveler.copyWith(on: enhance && dynMode));
  return s.copyWith(preset: s.matchingPreset());
}
