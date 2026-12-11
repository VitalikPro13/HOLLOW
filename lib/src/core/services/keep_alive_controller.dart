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

/// Holds nothing: iOS (uploads only while Hollow is open) and the desktops.
/// Android's binding is `AndroidKeepAlive` (storage_keep_alive.dart).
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
/// the large send's pass: on while any runs, off once none does. The
/// notification follows the oldest one running, so two uploads never make it
/// flip between files.
class KeepAliveController {
  KeepAliveController._();
  static final KeepAliveController instance = KeepAliveController._();

  /// Swapped by a platform binding (and tests). Never throws into a caller.
  KeepAliveBinding binding = const NoKeepAlive();

  final Map<String, ({String name, int percent})> _running = {};
  ({String name, int percent})? _shown;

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
    if (wasIdle) {
      final first = _running.values.first;
      _shown = first;
      _safely(() => binding.start(first.name, first.percent));
    } else {
      _show();
    }
  }

  void _end(String key) {
    if (_running.remove(key) == null) return;
    if (_running.isEmpty) {
      _shown = null;
      _safely(binding.stop);
    } else {
      _show();
    }
  }

  void _show({bool force = false}) {
    final first = _running.values.first;
    if (!force && first == _shown) return;
    _shown = first;
    _safely(() => binding.update(first.name, first.percent));
  }

  /// Posts what is shown again, for a binding whose own filter changed (App
  /// Lock rising hides the file name).
  void refresh() {
    if (_running.isNotEmpty) _show(force: true);
  }

  /// Ends every hold at once: the app is being wiped. Stops the binding even
  /// when nothing seems to run, since it is only a signal.
  void stopAll() {
    _running.clear();
    _shown = null;
    _safely(binding.stop);
  }

  void _safely(void Function() f) {
    try {
      f();
    } catch (_) {}
  }

  @visibleForTesting
  void resetForTest() {
    _running.clear();
    _shown = null;
    binding = const NoKeepAlive();
  }
}
