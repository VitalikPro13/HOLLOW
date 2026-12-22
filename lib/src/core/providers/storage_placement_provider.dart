import 'dart:async';

import 'package:flutter/foundation.dart' show mapEquals;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;

/// One of OUR posts on its way to our storage node, as this device sees it.
class OwnPlacement {
  final String fileId;

  /// queued | uploading | waiting | placed | failed | dropped.
  final String state;
  final String? why;
  final BigInt sent;
  final BigInt total;
  final bool nodeOnly;

  /// Known only from a store read: events leave the last read's value, and
  /// [OwnPlacementsNotifier.friendsAnswered] reads it again.
  final bool friendDeclined;

  /// A node-only post whose friend has not answered our offer yet (store read too).
  final bool friendUnanswered;

  const OwnPlacement({
    required this.fileId,
    required this.state,
    this.why,
    required this.sent,
    required this.total,
    required this.nodeOnly,
    this.friendDeclined = false,
    this.friendUnanswered = false,
  });

  factory OwnPlacement.fromFfi(node_api.PlacementFfi f) => OwnPlacement(
        fileId: f.fileId,
        state: f.state,
        why: f.why,
        sent: f.sent,
        total: f.total,
        nodeOnly: f.nodeOnly,
        friendDeclined: f.friendDeclined,
        friendUnanswered: f.friendUnanswered,
      );

  /// This row with the friend's answer as [read] has it.
  OwnPlacement answeredAs(OwnPlacement read) => OwnPlacement(
        fileId: fileId,
        state: state,
        why: why,
        sent: sent,
        total: total,
        nodeOnly: nodeOnly,
        friendDeclined: read.friendDeclined,
        friendUnanswered: read.friendUnanswered,
      );

  @override
  bool operator ==(Object other) =>
      other is OwnPlacement &&
      other.fileId == fileId &&
      other.state == state &&
      other.why == why &&
      other.sent == sent &&
      other.total == total &&
      other.nodeOnly == nodeOnly &&
      other.friendDeclined == friendDeclined &&
      other.friendUnanswered == friendUnanswered;

  @override
  int get hashCode =>
      Object.hash(fileId, state, why, sent, total, nodeOnly, friendDeclined,
          friendUnanswered);
}

/// This device's placement rows by file id. Cards ask for their own row with
/// [OwnPlacementsNotifier.want]; `FilePlacement` events keep it current.
///
/// The store read is sync FFI, so wants from one frame are batched into ONE
/// call, and each id is read once (events carry every later change).
class OwnPlacementsNotifier extends StateNotifier<Map<String, OwnPlacement>> {
  OwnPlacementsNotifier() : super(const {});

  final Set<String> _asked = {};
  final Set<String> _pending = {};
  bool _flushQueued = false;

  /// Reads [fileId]'s row soon (never during the caller's build).
  void want(String fileId) {
    if (fileId.isEmpty || !_asked.add(fileId)) return;
    _pending.add(fileId);
    if (_flushQueued) return;
    _flushQueued = true;
    scheduleMicrotask(_flush);
  }

  void _flush() {
    _flushQueued = false;
    if (!mounted || _pending.isEmpty) return;
    final ids = _pending.toList();
    _pending.clear();
    _read(ids);
  }

  /// Reads [fileIds] again now, after a Try again or a lost event.
  void reread(List<String> fileIds) => _read(fileIds);

  /// A friend's answer to our offer may have moved: every node-only post is
  /// read again for it. Only the answer is taken, since the stored upload runs
  /// behind the events.
  void friendsAnswered() => _readAnswers([
        for (final p in state.values)
          if (p.nodeOnly) p.fileId,
      ]);

  void _readAnswers(List<String> ids) {
    if (!mounted || ids.isEmpty) return;
    final next = Map<String, OwnPlacement>.from(state);
    for (final read in _rowsOf(ids)) {
      final now = next[read.fileId]?.answeredAs(read);
      if (now != null) next[read.fileId] = now;
    }
    if (!mapEquals(next, state)) state = next;
  }

  void _read(List<String> ids) {
    final rows = _rowsOf(ids);
    if (rows.isEmpty || !mounted) return;
    state = {...state, for (final r in rows) r.fileId: r};
  }

  List<OwnPlacement> _rowsOf(List<String> ids) {
    try {
      return [
        for (final r in node_api.storageNodePlacements(fileIds: ids))
          OwnPlacement.fromFfi(r),
      ];
    } catch (_) {
      // No store (locked, wiped, tests): the card shows nothing extra.
      return const [];
    }
  }

  /// A `FilePlacement` event: replaces the row, keeping what only a read knows.
  void onEvent({
    required String fileId,
    required String state,
    String? why,
    required BigInt sent,
    required BigInt total,
    required bool nodeOnly,
  }) {
    final prev = this.state[fileId];
    final row = OwnPlacement(
      fileId: fileId,
      state: state,
      why: why,
      sent: sent,
      total: total,
      nodeOnly: nodeOnly,
      friendDeclined: prev?.friendDeclined ?? false,
      friendUnanswered: prev?.friendUnanswered ?? false,
    );
    if (prev == row) return;
    this.state = {...this.state, fileId: row};
    if (_asked.add(fileId) && nodeOnly) {
      scheduleMicrotask(() => _readAnswers([fileId]));
    }
  }
}

final ownPlacementsProvider =
    StateNotifierProvider<OwnPlacementsNotifier, Map<String, OwnPlacement>>(
        (ref) {
  final placements = OwnPlacementsNotifier();
  ref.listen(
      storageNodeRevisionProvider, (_, _) => placements.friendsAnswered());
  return placements;
});
