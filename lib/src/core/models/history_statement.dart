/// Why a device's history of a channel begins later than the channel's. Rust and
/// archive manifests carry it as a string; anything this build does not know is
/// [other], so a statement from a newer build still shows.
enum HistoryReason { cleared, joinedLater, window, retention, other }

HistoryReason historyReasonOf(String reason) => switch (reason) {
      'cleared' => HistoryReason.cleared,
      'joined_later' => HistoryReason.joinedLater,
      'window' => HistoryReason.window,
      'retention' => HistoryReason.retention,
      _ => HistoryReason.other,
    };

/// Where a device's history of a channel begins, when it lacks the start: this
/// device's own (`channel_history_coverage`) or the one an archive states. Only
/// where it begins; a gap in the middle is never claimed.
class HistoryStatement {
  /// The oldest message the device holds the channel from, when it holds any
  /// past where it lacks history.
  final DateTime? from;
  final HistoryReason reason;

  const HistoryStatement({required this.from, required this.reason});

  /// `null` (no known gap at the start, never proof of a whole channel) when
  /// neither value is present.
  static HistoryStatement? fromWire(int? fromMs, String? reason) {
    if (fromMs == null && reason == null) return null;
    return HistoryStatement(
      from: fromMs == null ? null : DateTime.fromMillisecondsSinceEpoch(fromMs),
      reason: historyReasonOf(reason ?? ''),
    );
  }
}

/// One comparison of a channel with another member's copy: on [at] (when this
/// device asked) every message and change dated from [from] on matched it.
/// One member's word, never proof the channel is whole.
class HistoryCheck {
  final DateTime from;
  final DateTime at;

  const HistoryCheck({required this.from, required this.at});

  /// Both dates or none; anything else states no check.
  static HistoryCheck? fromWire(int? fromMs, int? atMs) {
    if (fromMs == null || atMs == null || fromMs > atMs) return null;
    return HistoryCheck(
      from: DateTime.fromMillisecondsSinceEpoch(fromMs),
      at: DateTime.fromMillisecondsSinceEpoch(atMs),
    );
  }
}
