import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/sync_progress_provider.dart';

/// Conversations whose older history arrives newest first, by the key the node
/// names them with (the friend's identity), until the node says the fill ended.
/// The DM twin of [SyncProgress.older].
class DmOlderProgressNotifier extends Notifier<Map<String, OlderProgress>> {
  /// A line no event touched for this long goes: a stalled fill (no holder
  /// online) sends nothing more, and a restarted node never ends its lines.
  static const stale = SyncProgressNotifier.staleOlder;

  /// The clock lines are aged by; tests move it.
  @visibleForTesting
  static DateTime Function() now = DateTime.now;

  Timer? _prune;

  @override
  Map<String, OlderProgress> build() {
    ref.onDispose(() => _prune?.cancel());
    return const {};
  }

  void update(String peerId, int loaded, double? reached, {bool done = false}) {
    final next = {..._fresh()};
    if (done) {
      next.remove(peerId);
    } else {
      next[peerId] = OlderProgress(loaded: loaded, reached: reached, at: now());
    }
    state = next;
    _armPrune();
  }

  Map<String, OlderProgress> _fresh() {
    final cutoff = now().subtract(stale);
    return {
      for (final e in state.entries)
        if (e.value.at.isAfter(cutoff)) e.key: e.value
    };
  }

  void _armPrune() {
    _prune?.cancel();
    _prune = null;
    if (state.isEmpty) return;
    final oldest =
        state.values.map((p) => p.at).reduce((a, b) => a.isBefore(b) ? a : b);
    final due = oldest.add(stale).difference(now());
    _prune = Timer(
        due.isNegative ? Duration.zero : due + const Duration(milliseconds: 1),
        () {
      final kept = _fresh();
      if (kept.length != state.length) state = kept;
      _armPrune();
    });
  }
}

final dmOlderProgressProvider =
    NotifierProvider<DmOlderProgressNotifier, Map<String, OlderProgress>>(
        DmOlderProgressNotifier.new);
