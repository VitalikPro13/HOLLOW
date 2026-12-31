import 'package:flutter/foundation.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;

import 'media_quality_probe.dart';

/// What this device's live calls ask of its uplink, over every link at once.
@immutable
class CallLoad {
  /// Outgoing media, summed over the links.
  final int outBps;

  /// The lowest `availableOutgoingBitrate` any link reports.
  final int? availOutBps;

  /// The worst outbound loss (0..1) the far ends report.
  final double? lossOut;

  /// The worst round trip.
  final int? rttMs;

  const CallLoad({
    required this.outBps,
    this.availOutBps,
    this.lossOut,
    this.rttMs,
  });

  @override
  bool operator ==(Object other) =>
      other is CallLoad &&
      other.outBps == outBps &&
      other.availOutBps == availOutBps &&
      other.lossOut == lossOut &&
      other.rttMs == rttMs;

  @override
  int get hashCode => Object.hash(outBps, availOutBps, lossOut, rttMs);

  @override
  String toString() =>
      'CallLoad(out=$outBps avail=$availOutBps loss=$lossOut rtt=$rttMs)';
}

/// Hands the storage node's uploader (Rust, D16) the call load from the
/// samples the link watchdogs ALREADY take: no stats read of its own.
///
/// Every watchdog notes its sample here; the aggregate over the links sampled
/// recently goes to Rust at most once a second. Nothing here can throw into a
/// watchdog's loop: a failing push is swallowed.
class CallLoadReport {
  CallLoadReport({
    void Function(CallLoad load)? push,
    DateTime Function()? now,
  })  : _push = push ?? _pushToRust,
        _now = now ?? DateTime.now;

  static CallLoadReport instance = CallLoadReport();

  /// A link not sampled for this long no longer counts (a watchdog samples
  /// every 2 s; a closed connection stops answering).
  static const Duration freshFor = Duration(seconds: 6);

  /// Pushes closer together than this are skipped (a mesh has a watchdog
  /// per peer, each sampling on its own beat).
  static const Duration minGap = Duration(milliseconds: 900);

  final void Function(CallLoad load) _push;
  final DateTime Function() _now;
  final Map<Object, ({MediaQualitySample sample, DateTime at})> _links = {};
  DateTime? _lastPush;

  /// [link]'s newest sample. Never throws.
  void note(Object link, MediaQualitySample sample) {
    try {
      final now = _now();
      _links[link] = (sample: sample, at: now);
      final last = _lastPush;
      if (last != null && now.difference(last) < minGap) return;
      final load = aggregate();
      if (load == null) return;
      _lastPush = now;
      _push(load);
    } catch (_) {}
  }

  /// [link] stopped (its watchdog did).
  void forget(Object link) {
    try {
      _links.remove(link);
    } catch (_) {}
  }

  /// The load over the links sampled within [freshFor]; null when none was.
  CallLoad? aggregate() {
    final now = _now();
    _links.removeWhere((_, e) => now.difference(e.at) > freshFor);
    if (_links.isEmpty) return null;
    var out = 0;
    int? avail;
    double? loss;
    double? rtt;
    for (final e in _links.values) {
      final s = e.sample;
      out += s.outBps ?? 0;
      final a = s.availableOutgoingBps;
      if (a != null && (avail == null || a < avail)) avail = a;
      for (final l in [s.audioLossOut, s.videoLossOut]) {
        if (l != null && (loss == null || l > loss)) loss = l;
      }
      final r = s.rttMs;
      if (r != null && (rtt == null || r > rtt)) rtt = r;
    }
    return CallLoad(
      outBps: out,
      availOutBps: avail,
      lossOut: loss,
      rttMs: rtt?.round(),
    );
  }

  @visibleForTesting
  int get linkCount => _links.length;

  static void _pushToRust(CallLoad load) {
    try {
      node_api.storageNodeCallLoad(
        outBps: BigInt.from(load.outBps),
        availOutBps:
            load.availOutBps == null ? null : BigInt.from(load.availOutBps!),
        lossOut: load.lossOut,
        rttMs: load.rttMs,
      );
    } catch (_) {}
  }
}
