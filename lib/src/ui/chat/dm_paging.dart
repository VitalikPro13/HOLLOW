import 'dart:async';
import 'dart:math';

import 'package:flutter/widgets.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

/// Scroll-up paging of one DM pane, shared by the desktop pane and the phone
/// route: near the top it reads older rows from this device, and once scrolling
/// stops with the reader back among the newest rows it lets the far older ones
/// go. Only the OLDEST end ever changes, which in a reversed list leaves every
/// row on screen where it is. The newest end always stays in memory (unlike a
/// channel's window), so arrivals, the unread mark and the conversation list's
/// preview never see a pane reading far back; reading back stops at
/// [ChatNotifier.hardCap] rows.
class DmPager {
  DmPager({
    required this.peerId,
    required this.notifier,
    required this.raw,
    required this.positions,
    required this.alive,
  }) : _chats = notifier() {
    _chats.paneOpened(peerId, _isAway, shows: _shows);
  }

  final String peerId;
  final ChatNotifier Function() notifier;

  /// The conversation's rows in memory, oldest first.
  final List<ChatMessage> Function() raw;
  final ItemPositionsListener positions;
  final bool Function() alive;

  /// Display rows within this many of the top start the next page.
  static const nearRows = 30;

  /// The display list of the last build; positions describe its layout.
  List<ChatMessage> shown = const [];

  /// Kept because `ref` is gone by the time a pane disposes.
  final ChatNotifier _chats;

  /// Whether the newest row shown is off screen.
  bool _isAway() {
    final pos = positions.itemPositions.value;
    return pos.isNotEmpty && !pos.any((p) => p.index <= 0);
  }

  /// How much of the screen a post must have above the row it lands on to be seen
  /// there: less shows a sliver of it.
  static const _seenShare = 0.1;

  /// Whether the place of a post of [at], right above the first newer row, is on
  /// screen. Null when no row shown is newer, or before the first layout.
  bool? _shows(DateTime at) {
    final pos = positions.itemPositions.value;
    final below = shown.indexWhere((m) => m.timestamp.isAfter(at));
    if (pos.isEmpty || below < 0) return null;
    // A reversed list measures from the bottom: the trailing edge is a row's top.
    return pos.any((p) =>
        p.index == shown.length - 1 - below &&
        p.itemTrailingEdge > 0 &&
        p.itemTrailingEdge <= 1 - _seenShare);
  }

  bool _busy = false;
  bool _scrolling = false;
  Timer? _trimTimer;

  void dispose() {
    _trimTimer?.cancel();
    _chats.paneClosed(peerId, _isAway);
  }

  /// From the pane's positions listener, and after the rows changed under a
  /// reader sitting at the top (rows landed below the oldest one read).
  void onPositions() {
    if (_busy || !alive()) return;
    final pos = positions.itemPositions.value;
    if (pos.isEmpty || shown.isEmpty) return;
    final maxRev = pos.map((p) => p.index).reduce(max);
    if (maxRev >= shown.length - 1 - nearRows &&
        !notifier().olderDone(peerId) &&
        raw().isNotEmpty) {
      _older();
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
      added = await notifier().loadOlder(peerId);
    } finally {
      _busy = false;
    }
    if (!alive()) return;
    _scheduleTrim();
    // An album folds many rows into one, so look again once it is laid out.
    if (added > 0) {
      WidgetsBinding.instance.addPostFrameCallback((_) => onPositions());
    }
  }

  void _scheduleTrim() {
    _trimTimer?.cancel();
    if (_scrolling) return;
    _trimTimer = Timer(const Duration(milliseconds: 250), _trim);
  }

  void _trim() {
    if (_busy || _scrolling || !alive()) return;
    final rows = raw();
    if (rows.length <= ChatNotifier.softCap) return;
    final at = <String, int>{
      for (var i = 0; i < rows.length; i++)
        if (rows[i].messageId != null) rows[i].messageId!: i,
    };
    var lo = rows.length;
    for (final p in positions.itemPositions.value) {
      final i = shown.length - 1 - p.index;
      if (i < 0 || i >= shown.length) continue;
      final j = at[shown[i].messageId];
      if (j != null && j < lo) lo = j;
    }
    if (lo == rows.length) return;
    final start = trimStart(rows, shown, lo);
    if (start > 0) notifier().trimOlder(peerId, start);
  }

  /// How many of the oldest [rows] a trim lets go while raw row [lo] is the
  /// oldest on screen: down to [ChatNotifier.softCap] rows, keeping more than
  /// [nearRows] SHOWN rows above the screen, so the trim never puts the reader
  /// within reach of the top it cut (an album folds many raw rows into one shown
  /// row; counting raw rows would read the same page again, forever).
  @visibleForTesting
  static int trimStart(List<ChatMessage> rows, List<ChatMessage> shown, int lo) {
    final shownIds = {
      for (final m in shown)
        if (m.messageId != null) m.messageId!
    };
    var start = min(lo, max(0, rows.length - ChatNotifier.softCap));
    var above = 0;
    for (var i = start; i < lo; i++) {
      if (shownIds.contains(rows[i].messageId)) above++;
    }
    while (above <= nearRows && start > 0) {
      start--;
      if (shownIds.contains(rows[start].messageId)) above++;
    }
    return start;
  }
}
