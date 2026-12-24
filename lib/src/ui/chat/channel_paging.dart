import 'dart:async';
import 'dart:math';

import 'package:flutter/widgets.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

/// The freeze length (a prefix of the raw oldest-first list) that still ends at the
/// newest row [prev] showed under [frozen], after the list became [next]: older rows
/// put on top or let go, or a row deleted, never move what is on screen.
int? frozenLenAfter(List<ChannelChatMessage> prev,
        List<ChannelChatMessage> next, int? frozen) =>
    frozenLenAfterBy(prev, next, frozen, (m) => m.messageId);

/// [frozenLenAfter] for any row type, a DM pane's too.
int? frozenLenAfterBy<M>(
    List<M> prev, List<M> next, int? frozen, String? Function(M) idOf) {
  if (frozen == null) return null;
  final shown = frozen.clamp(0, prev.length);
  if (shown == 0) return 0;
  final at = <String, int>{
    for (var i = 0; i < next.length; i++)
      if (idOf(next[i]) != null) idOf(next[i])!: i,
  };
  for (var i = shown - 1; i >= 0; i--) {
    final id = idOf(prev[i]);
    final j = id == null ? next.indexOf(prev[i]) : at[id];
    if (j != null && j >= 0) return j + 1;
  }
  return frozen.clamp(0, next.length);
}

/// Whether [next] ends in a row [prev] did not hold, so something came in at the bottom.
/// Their lengths do not say: a reload lets older rows go for the ones that landed, and
/// older rows are put on top.
bool endsInNewRow<M>(List<M> prev, List<M> next, String? Function(M) idOf) {
  if (next.isEmpty) return false;
  final id = idOf(next.last);
  return !prev.reversed
      .any((m) => id == null ? identical(m, next.last) : idOf(m) == id);
}

/// Scroll-up paging of one channel pane, shared by the desktop pane and the phone
/// route: near the top it reads older rows from this device, near the bottom of a
/// window that let its newest rows go it reads newer ones, and once scrolling stops it
/// trims memory to [ChannelChatNotifier.softCap] rows around what is on screen. Rows
/// put on top keep their reversed indices, so nothing moves; a trim or a forward page
/// shifts them, so the row on screen is put back at its edge in the same turn, before
/// a frame.
class ChannelPager {
  ChannelPager({
    required this.serverId,
    required this.channelId,
    required this.notifier,
    required this.window,
    required this.raw,
    required this.display,
    required this.scroll,
    required this.positions,
    required this.alive,
    this.peek,
  });

  /// A windowed device's peek past the rows it keeps (T5); `null` for none.
  final PeekHooks? peek;

  final String serverId;
  final String channelId;
  final ChannelChatNotifier Function() notifier;
  final ChannelWindow Function() window;

  /// The channel's rows in memory, oldest first.
  final List<ChannelChatMessage> Function() raw;

  /// What the pane would show for a raw list (freeze cut, blocked senders, albums).
  final List<ChannelChatMessage> Function(List<ChannelChatMessage>) display;
  final ItemScrollController scroll;
  final ItemPositionsListener positions;
  final bool Function() alive;

  /// Display rows within this many of either end start the next page.
  static const nearRows = 30;

  /// The display list of the last build; positions describe its layout.
  List<ChannelChatMessage> shown = const [];

  bool _busy = false;
  bool _scrolling = false;
  Timer? _trimTimer;

  void dispose() => _trimTimer?.cancel();

  /// From the pane's positions listener.
  void onPositions() {
    if (_busy || !alive()) return;
    final pos = positions.itemPositions.value;
    if (pos.isEmpty || shown.isEmpty) return;
    var minRev = pos.first.index, maxRev = pos.first.index;
    for (final p in pos) {
      if (p.index < minRev) minRev = p.index;
      if (p.index > maxRev) maxRev = p.index;
    }
    final w = window();
    final top = maxRev >= shown.length - 1 - nearRows;
    final p = peek;
    if (p != null && p.detached() && minRev <= nearRows) {
      p.newer();
    } else if (!w.olderDone && top && raw().isNotEmpty) {
      _older();
    } else if (p != null && top) {
      p.older();
    } else if (w.detached && minRev <= nearRows) {
      _newer();
    }
  }

  /// From a NotificationListener around the list: trims wait for scrolling to stop.
  bool onScrollNotification(ScrollNotification n) {
    if (n is ScrollStartNotification) {
      _scrolling = true;
      _trimTimer?.cancel();
    } else if (n is ScrollEndNotification) {
      _scrolling = false;
      _scheduleTrim();
    }
    return false;
  }

  Future<void> _older() async {
    _busy = true;
    var added = 0;
    try {
      added = await notifier().loadOlder(serverId, channelId);
    } finally {
      _busy = false;
    }
    if (!alive()) return;
    _scheduleTrim();
    // The display may hide what came (a blocked sender, an album), so look again once
    // it is laid out; loadOlder itself stops at the hard cap and at the oldest row.
    if (added > 0) {
      WidgetsBinding.instance.addPostFrameCallback((_) => onPositions());
    }
  }

  Future<void> _newer() async {
    _busy = true;
    var added = 0;
    try {
      added = await notifier().loadNewer(serverId, channelId);
    } finally {
      _busy = false;
    }
    // Still before the frame that lays the longer list out: [shown] and the positions
    // describe the old one.
    if (!alive() || added == 0) return;
    final anchor = _anchor();
    if (anchor != null) _restore(anchor);
    _scheduleTrim();
  }

  void _scheduleTrim() {
    _trimTimer?.cancel();
    if (_scrolling) return;
    _trimTimer = Timer(const Duration(milliseconds: 250), _trim);
  }

  void _trim() {
    if (_busy || _scrolling || !alive()) return;
    _trimSaved();
    _trimPeek();
  }

  /// The peek cache's slide (T5): about [ChannelChatNotifier.softCap] rows and at most
  /// [ChannelPeekNotifier.softBytes] around the peeked rows on screen, more than
  /// [nearRows] shown rows each side; the end farther from the reader goes.
  void _trimPeek() {
    final p = peek;
    if (p == null) return;
    final rows = p.rows();
    int bytes(int from, int to) {
      var sum = 0;
      for (var i = from; i < to; i++) {
        sum += ChannelPeekNotifier.bytesOf(rows[i]);
      }
      return sum;
    }
    if (rows.length <= ChannelChatNotifier.softCap && bytes(0, rows.length) <= ChannelPeekNotifier.softBytes) return;
    final anchor = _anchor();
    if (anchor == null) return;
    final at = <String, int>{
      for (var i = 0; i < rows.length; i++)
        if (rows[i].messageId != null) rows[i].messageId!: i,
    };
    var lo = rows.length, hi = -1;
    for (final pos in positions.itemPositions.value) {
      final i = shown.length - 1 - pos.index;
      if (i < 0 || i >= shown.length) continue;
      final j = at[shown[i].messageId];
      if (j == null) continue;
      if (j < lo) lo = j;
      if (j > hi) hi = j;
    }
    // Reading the rows kept below: the peeked rows next to them stay.
    if (hi < 0) lo = hi = rows.length - 1;
    var (start, end) = trimRange(rows, shown, lo, hi);
    while (bytes(start, end) > ChannelPeekNotifier.softBytes) {
      final above = lo - start, below = end - 1 - hi;
      if (above > nearRows && above >= below) {
        start++;
      } else if (below > nearRows) {
        end--;
      } else {
        break;
      }
    }
    if (start == 0 && end == rows.length) return;
    p.trim(start, end);
    _restore(anchor);
  }

  void _trimSaved() {
    final rows = raw();
    const cap = ChannelChatNotifier.softCap;
    if (rows.length <= cap) return;
    final anchor = _anchor();
    if (anchor == null) return;
    final rawAt = <String, int>{
      for (var i = 0; i < rows.length; i++)
        if (rows[i].messageId != null) rows[i].messageId!: i,
    };
    var lo = rows.length, hi = -1;
    for (final p in positions.itemPositions.value) {
      final i = shown.length - 1 - p.index;
      if (i < 0 || i >= shown.length) continue;
      final at = rawAt[shown[i].messageId];
      if (at == null) continue;
      if (at < lo) lo = at;
      if (at > hi) hi = at;
    }
    if (hi < 0) return;
    final (start, end) = trimRange(rows, shown, lo, hi);
    if (start == 0 && end == rows.length) return;
    notifier().trim(serverId, channelId, start, end);
    _restore(anchor);
  }

  /// The rows a trim keeps of [rows] while raw rows [lo]..[hi] are on screen: about
  /// [ChannelChatNotifier.softCap] around them, every row on screen, and more than
  /// [nearRows] SHOWN rows on each side that has rows to let go. A run the display
  /// hides (a blocked sender) is counted in shown rows, never raw ones; else a trim
  /// would put the screen back within reach of the edge it cut and paging would read
  /// the same run again, forever.
  @visibleForTesting
  static (int, int) trimRange(List<ChannelChatMessage> rows,
      List<ChannelChatMessage> shown, int lo, int hi) {
    const cap = ChannelChatNotifier.softCap;
    final shownIds = {for (final m in shown) if (m.messageId != null) m.messageId!};
    bool isShown(ChannelChatMessage m) => shownIds.contains(m.messageId);
    final mid = (lo + hi) ~/ 2;
    final int first = (mid - cap ~/ 2).clamp(0, max(0, rows.length - cap));
    var start = min<int>(first, lo);
    var end = max<int>(min<int>(rows.length, first + cap), hi + 1);
    var above = 0;
    for (var i = start; i < lo; i++) {
      if (isShown(rows[i])) above++;
    }
    while (above <= nearRows && start > 0) {
      start--;
      if (isShown(rows[start])) above++;
    }
    var below = 0;
    for (var i = hi + 1; i < end; i++) {
      if (isShown(rows[i])) below++;
    }
    while (below <= nearRows && end < rows.length) {
      if (isShown(rows[end])) below++;
      end++;
    }
    return (start, end);
  }

  /// The row a merge should keep in memory: the lowest one on screen.
  String? readerRowId() => alive() ? _anchor()?.id : null;

  /// After the list changed under a reader (rows filled in below what is on screen, a
  /// row deleted there): the top row on screen is put back at its edge, before the
  /// frame. Nothing moves when the rows below it did not change.
  void holdPlace() {
    if (!alive() || !scroll.isAttached) return;
    final anchor = _anchor(top: true);
    if (anchor == null) return;
    final before = shown.indexWhere((m) => m.messageId == anchor.id);
    final next = display(raw());
    final after = next.indexWhere((m) => m.messageId == anchor.id);
    if (before < 0 || after < 0) return;
    if (shown.length - 1 - before == next.length - 1 - after) return;
    scroll.jumpTo(index: next.length - 1 - after, alignment: anchor.edge);
  }

  /// When the display hides every row in memory (the newest page is all from a blocked
  /// sender), the list has no rows to scroll and no positions to page from: older rows
  /// are read until one shows, up to the hard cap or the oldest row on this device.
  Future<void> revealPastHidden() async {
    if (_busy || !alive()) return;
    _busy = true;
    try {
      while (alive() && raw().isNotEmpty && display(raw()).isEmpty) {
        final w = window();
        if (w.olderDone || raw().length >= ChannelChatNotifier.hardCap) break;
        if (await notifier().loadOlder(serverId, channelId) == 0) break;
      }
    } finally {
      _busy = false;
    }
  }

  /// The lowest (or [top]) row on screen and where its leading (bottom) edge sits.
  ({String id, double edge})? _anchor({bool top = false}) {
    ItemPosition? best;
    for (final p in positions.itemPositions.value) {
      if (p.itemTrailingEdge <= 0 || p.itemLeadingEdge >= 1) continue;
      if (best == null || (top ? p.index > best.index : p.index < best.index)) {
        best = p;
      }
    }
    if (best == null) return null;
    final i = shown.length - 1 - best.index;
    if (i < 0 || i >= shown.length) return null;
    final id = shown[i].messageId;
    return id == null ? null : (id: id, edge: best.itemLeadingEdge);
  }

  void _restore(({String id, double edge}) anchor) {
    if (!scroll.isAttached) return;
    final next = display(raw());
    final i = next.indexWhere((m) => m.messageId == anchor.id);
    if (i < 0) return;
    scroll.jumpTo(index: next.length - 1 - i, alignment: anchor.edge);
  }
}

/// What a pager needs of a channel's peek (T5).
class PeekHooks {
  const PeekHooks({
    required this.rows,
    required this.detached,
    required this.older,
    required this.newer,
    required this.trim,
  });

  /// The peek cache, oldest first.
  final List<ChannelChatMessage> Function() rows;
  final bool Function() detached;
  final void Function() older;
  final void Function() newer;
  final void Function(int start, int end) trim;
}
