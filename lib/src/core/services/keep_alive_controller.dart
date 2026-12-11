import 'package:flutter/foundation.dart';

/// What keeps the process alive while a node-only upload or a large send's
/// pass runs with the app in the background (D15). The upload itself stays in
/// Rust; a binding only holds the process and shows the progress notification
/// ("Copying to your storage node", "{file}, {percent}%").
abstract class KeepAliveBinding {
  void start(String fileName, int percent);
  void update(String fileName, int percent);
  void stop();
}

/// Holds nothing. Every platform today: the Android user-initiated job and
/// dataSync service are session A's to build (A-S7-9, pending); iOS uploads
/// only while Hollow is open.
class NoKeepAlive implements KeepAliveBinding {
  const NoKeepAlive();
  @override
  void start(String fileName, int percent) {}
  @override
  void update(String fileName, int percent) {}
  @override
  void stop() {}
}

/// Drives the binding from `FilePlacement` events of node-only posts and from
/// the large send's pass: on while any runs, off once none does.
class KeepAliveController {
  KeepAliveController._();
  static final KeepAliveController instance = KeepAliveController._();

  /// Swapped by a platform binding (and tests). Never throws into a caller.
  KeepAliveBinding binding = const NoKeepAlive();

  final Map<String, ({String name, int percent})> _running = {};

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
    final active = state == 'queued' || state == 'uploading';
    if (!active) {
      _end(fileId);
      return;
    }
    final percent = total > BigInt.zero
        ? (sent * BigInt.from(100) ~/ total).toInt().clamp(0, 100)
        : 0;
    _begin(fileId, fileName, percent);
  }

  /// A large send's pass started ([percent] of it read) or moved on.
  void onLargePass(String key, String fileName, int percent) =>
      _begin(key, fileName, percent);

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

  void _begin(String key, String fileName, int percent) {
    final wasIdle = _running.isEmpty;
    _running[key] = (name: fileName, percent: percent);
    _safely(() => wasIdle
        ? binding.start(fileName, percent)
        : binding.update(fileName, percent));
  }

  void _end(String key) {
    if (_running.remove(key) == null) return;
    if (_running.isEmpty) {
      _safely(binding.stop);
    } else {
      final next = _running.values.first;
      _safely(() => binding.update(next.name, next.percent));
    }
  }

  void _safely(void Function() f) {
    try {
      f();
    } catch (_) {}
  }

  @visibleForTesting
  void resetForTest() {
    _running.clear();
    binding = const NoKeepAlive();
  }
}
