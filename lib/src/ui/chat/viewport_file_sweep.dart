import 'dart:async';
import 'dart:math' as math;

import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

import 'package:hollow/src/core/album_grouping.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';

/// Pulls the files of the channel rows on screen, for the desktop pane and the phone.
///
/// A pass runs once the rows have settled, and again while one ends at its file cap;
/// each asks only for files its channel visit has not, so passes end by themselves.
class ViewportFileSweep {
  ViewportFileSweep({
    required this.positions,
    required this.rows,
    required this.sweep,
  });

  final ItemPositionsListener positions;

  /// The rows drawn, oldest first, and the albums folded into them. Read only when a
  /// pass runs, since building them walks the whole loaded history; null when the
  /// surface is gone.
  final ({
    List<ChannelChatMessage> display,
    AlbumCollapse<ChannelChatMessage> albums,
  })?
      Function() rows;

  /// Asks for the files of rows [first] to [last]; true when the pass ended at its cap.
  final Future<bool> Function(
    List<ChannelChatMessage> display,
    AlbumCollapse<ChannelChatMessage> albums,
    int first,
    int last,
  ) sweep;

  static const _settle = Duration(milliseconds: 300);
  static const _betweenPasses = Duration(seconds: 2);

  Timer? _timer;
  bool _disposed = false;

  /// The rows on screen moved or were built again: a pass once they rest. The list says
  /// so for every rebuild, also for one that moves nothing, like a seventh photo joining
  /// an album.
  void onMoved() {
    _timer?.cancel();
    _timer = Timer(_settle, _pass);
  }

  Future<void> _pass() async {
    final seen = positions.itemPositions.value;
    final list = seen.isEmpty ? null : rows();
    if (list == null || list.display.isEmpty) return;
    // Positions count from the newest row.
    final newest = list.display.length - 1;
    final indices = seen.map((p) => p.index);
    final first = (newest - indices.reduce(math.max)).clamp(0, newest);
    final last = (newest - indices.reduce(math.min)).clamp(0, newest);
    if (await sweep(list.display, list.albums, first, last)) {
      // A scroll meanwhile has a sooner pass due, which goes on from here.
      if (_disposed || (_timer?.isActive ?? false)) return;
      _timer = Timer(_betweenPasses, _pass);
    }
  }

  void dispose() {
    _disposed = true;
    _timer?.cancel();
  }
}
