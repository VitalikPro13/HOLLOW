import 'dart:async';

import 'package:flutter/foundation.dart';

/// What the hold shows and reports: the oldest upload's name and percent, and
/// the network bytes of the whole hold so far (Android sizes a transfer job
/// by them).
typedef KeepAliveView = ({
  String name,
  int percent,
  int sentBytes,
  int totalBytes,
});

/// What keeps the process alive while a node-only upload or a large send's
/// pass runs with the app in the background (D15). The upload itself stays in
/// Rust; a binding only holds the process and shows the progress notification
/// ("Copying to your storage node", "{file}, {percent}%").
abstract class KeepAliveBinding {
  void start(KeepAliveView view);
  void update(KeepAliveView view);
  void stop();

  /// The app is being wiped: ends the hold now and refuses every later start
  /// in this process.
  void wipe();
}

/// Holds nothing: iOS (uploads only while Hollow is open) and the desktops.
/// Android's binding is `AndroidKeepAlive` (storage_keep_alive.dart).
class NoKeepAlive implements KeepAliveBinding {
  const NoKeepAlive();
  @override
  void start(KeepAliveView view) {}
  @override
  void update(KeepAliveView view) {}
  @override
  void stop() {}
  @override
  void wipe() {}
}

class _Entry {
  _Entry(this.name, this.seen);
  String name;
  int percent = 0;
  int sent = 0;
  int total = 0;
  DateTime seen;
}

/// Drives the binding from `FilePlacement` events of node-only posts and from
/// the large send's pass: on while any runs, off once none does. The
/// notification follows the oldest one running, so two uploads never make it
/// flip between files.
///
/// Per-key ends alone are not trusted: one lost on the way would hold the
/// process for its whole life. Holds are checked against Rust's own queue
/// ([placementTruth]), and a key silent for [staleAfter] is let go.
class KeepAliveController {
  KeepAliveController._();
  static final KeepAliveController instance = KeepAliveController._();

  /// No event for this long ends a key's hold; a running upload or pass
  /// reports about once a second.
  static const staleAfter = Duration(minutes: 10);

  /// How often a hold is checked while one runs.
  static const checkEvery = Duration(seconds: 60);

  /// Progress events ask Rust about every held key at most this often; an end
  /// always asks, a new key asks about itself.
  static const askGap = Duration(seconds: 5);

  /// Swapped by a platform binding (and tests). Never throws into a caller.
  KeepAliveBinding binding = const NoKeepAlive();

  /// Rust's open placement state by file id (`storage_node_placements`); a
  /// file it does not list has no open job. Null, or a null answer, means it
  /// cannot be asked now and nothing is let go for it.
  Map<String, String>? Function(List<String> fileIds)? placementTruth;

  DateTime Function() clock = DateTime.now;

  final Map<String, _Entry> _running = {};

  /// Keys the person stopped from the Task Manager: never held again, while a
  /// new upload is.
  final Map<String, DateTime> _declined = {};

  /// Bytes sent by uploads that already ended in this hold.
  int _doneSent = 0;
  String? _shownKey;
  Timer? _timer;
  DateTime? _askedAt;
  bool _wiped = false;

  @visibleForTesting
  int get runningCount => _running.length;

  /// A node-only post's placement moved. [state] is Rust's placement state.
  void onNodeOnlyPlacement({
    required String fileId,
    required String fileName,
    required String state,
    required BigInt sent,
    required BigInt total,
  }) {
    if (_wiped) return;
    final active = state == 'queued' || state == 'uploading';
    final isNew = !_running.containsKey(fileId);
    if (!active) {
      _end(fileId, sent: sent.toInt());
    } else if (isNew && !_backedByRust(fileId)) {
      // A late report of a job Rust already let go (a hide, a kill, a prune)
      // never holds again: it would start and stop with every report.
      return;
    } else {
      final percent = total > BigInt.zero
          ? (sent * BigInt.from(100) ~/ total).toInt().clamp(0, 100)
          : 0;
      _begin(
        fileId,
        fileName,
        percent,
        sent: sent.toInt(),
        total: total.toInt(),
      );
    }
    _check(force: !active);
  }

  /// A large send's pass started ([percent] of it read) or moved on. It reads
  /// a local file, so it adds no network bytes.
  void onLargePass(String key, String fileName, int percent) {
    if (_wiped) return;
    _begin(key, fileName, percent);
  }

  /// A large send's pass ended, whatever its outcome.
  void onLargePassEnded(String key) => _end(key);

  /// Rust's `LargePass` event for the send [messageId]: on while it runs, off
  /// once it ended.
  void onLargePassEvent({
    required String messageId,
    required String name,
    required BigInt sent,
    required BigInt total,
    required bool done,
  }) {
    final key = 'pass:$messageId';
    if (done) {
      onLargePassEnded(key);
      return;
    }
    final percent = total > BigInt.zero
        ? (sent * BigInt.from(100) ~/ total).toInt().clamp(0, 100)
        : 0;
    onLargePass(key, name, percent);
  }

  /// The person stopped the hold from the Task Manager (Android said so and
  /// already let go): what it held is not held again, a new upload is.
  void onStoppedByUser() {
    if (_wiped) return;
    final now = clock();
    for (final key in _running.keys) {
      _declined[key] = now;
    }
    _idle();
  }

  void _begin(
    String key,
    String fileName,
    int percent, {
    int sent = 0,
    int total = 0,
  }) {
    final now = clock();
    if (_declined.containsKey(key)) {
      _declined[key] = now;
      return;
    }
    final wasIdle = _running.isEmpty;
    _running.putIfAbsent(key, () => _Entry(fileName, now))
      ..name = fileName
      ..percent = percent
      ..sent = sent < 0 ? 0 : sent
      ..total = total < 0 ? 0 : total
      ..seen = now;
    if (wasIdle) {
      final v = _view();
      _shownKey = _keyOf(v);
      _timer ??= Timer.periodic(checkEvery, (_) => check());
      _safely(() => binding.start(v));
    } else {
      _show();
    }
  }

  void _end(String key, {int sent = 0}) {
    _declined.remove(key);
    final e = _running.remove(key);
    if (e == null) return;
    _doneSent += sent > e.sent ? sent : e.sent;
    if (_running.isEmpty) {
      _idle();
      _safely(binding.stop);
    } else {
      _show();
    }
  }

  void _idle() {
    _running.clear();
    _shownKey = null;
    _doneSent = 0;
    if (_declined.isEmpty) {
      _timer?.cancel();
      _timer = null;
    }
  }

  KeepAliveView _view() {
    final first = _running.values.first;
    var sent = _doneSent, total = _doneSent;
    for (final e in _running.values) {
      sent += e.sent;
      total += e.total;
    }
    return (
      name: first.name,
      percent: first.percent,
      sentBytes: sent,
      totalBytes: total,
    );
  }

  // Bytes move with every event; a post goes out only when a percent the
  // person or the scheduler sees moved.
  static String _keyOf(KeepAliveView v) {
    final overall = v.totalBytes > 0 ? v.sentBytes * 100 ~/ v.totalBytes : 0;
    return '${v.name}\u0000${v.percent}\u0000$overall';
  }

  void _show({bool force = false}) {
    if (_wiped || _running.isEmpty) return;
    final v = _view();
    final key = _keyOf(v);
    if (!force && key == _shownKey) return;
    _shownKey = key;
    _safely(() => binding.update(v));
  }

  /// Posts what is shown again, for a binding whose own filter changed (App
  /// Lock rising hides the file name).
  void refresh() => _show(force: true);

  /// Lets go of every key Rust no longer runs and every key silent for
  /// [staleAfter]. Runs on a timer while anything is held.
  void check() => _check(force: true);

  void _check({required bool force}) {
    if (_wiped) return;
    if (_running.isEmpty && _declined.isEmpty) {
      _idle();
      return;
    }
    final now = clock();
    if (!force && _askedAt != null && now.difference(_askedAt!) < askGap) {
      return;
    }
    _askedAt = now;
    final files = {
      ..._running.keys,
      ..._declined.keys,
    }.where((k) => !k.startsWith('pass:')).toList();
    final truth = files.isEmpty ? null : _ask(files);
    final gone = <String>{};
    if (truth != null) {
      for (final f in files) {
        final s = truth[f];
        if (s != 'queued' && s != 'uploading') gone.add(f);
      }
    }
    for (final e in _running.entries) {
      if (now.difference(e.value.seen) > staleAfter) gone.add(e.key);
    }
    for (final e in _declined.entries) {
      if (now.difference(e.value) > staleAfter) gone.add(e.key);
    }
    for (final key in gone) {
      _end(key);
    }
    if (_running.isEmpty && _declined.isEmpty) _idle();
  }

  Map<String, String>? _ask(List<String> files) {
    try {
      return placementTruth?.call(files);
    } catch (_) {
      return null;
    }
  }

  /// Whether Rust still runs [fileId]'s job; yes when it cannot be asked.
  bool _backedByRust(String fileId) {
    final truth = _ask([fileId]);
    if (truth == null) return true;
    final s = truth[fileId];
    return s == 'queued' || s == 'uploading';
  }

  /// Ends every hold for good: the app is being wiped. Nothing after it, a
  /// late upload event included, holds again in this process; the binding is
  /// told even when nothing seems to run, since it is only a signal.
  void stopAll() {
    _wiped = true;
    _declined.clear();
    _idle();
    _safely(binding.wipe);
  }

  /// Ends every hold now without the wipe's latch: the app's providers are
  /// going.
  void release() {
    if (_wiped) return;
    _declined.clear();
    _idle();
    _safely(binding.stop);
  }

  void _safely(void Function() f) {
    try {
      f();
    } catch (_) {}
  }

  @visibleForTesting
  void resetForTest() {
    _declined.clear();
    _idle();
    _askedAt = null;
    _wiped = false;
    clock = DateTime.now;
    placementTruth = null;
    binding = const NoKeepAlive();
  }
}
