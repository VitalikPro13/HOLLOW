import 'dart:async';

import 'package:flutter/foundation.dart';

/// What the hold shows and reports: the oldest upload's name and percent
/// (`preparing`: of a large send's own pass, before anything goes to the node),
/// and the network bytes of the whole hold so far (Android sizes a transfer job
/// by them).
typedef KeepAliveView = ({
  String name,
  int percent,
  bool preparing,
  int sentBytes,
  int totalBytes,
});

/// What keeps the process alive while a node-only upload or a large send's
/// pass runs with the app in the background (D15). The upload itself stays in
/// Rust; a binding only holds the process and shows the progress notification
/// ("Preparing to send" or "Copying to your storage node", "{file}, {percent}%").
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
  _Entry(this.name, this.seen, {this.fromPass = false});
  String name;

  /// Held since the send's own pass, which names the file as the person does;
  /// the upload's events may not know the name yet.
  final bool fromPass;
  bool preparing = false;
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

  /// How long a finished pass still holds while its file is not stored yet
  /// (the node's status is read again in between, up to five seconds).
  static const handoverGrace = Duration(seconds: 15);

  /// Swapped by a platform binding (and tests). Never throws into a caller.
  KeepAliveBinding binding = const NoKeepAlive();

  /// Rust's open placement state by file id (`storage_node_placements`); a
  /// file it does not list has no open job. Null, or a null answer, means it
  /// cannot be asked now and nothing is let go for it.
  Map<String, String>? Function(List<String> fileIds)? placementTruth;

  /// Files the app knows to wait their turn for our node, by id and name, for
  /// the moment the last upload ends; [placementTruth] still judges each.
  Map<String, String> Function()? queuedFiles;

  /// Told when the last unsent post is settled: its row is written and its
  /// message is on the way out (true), or nothing will follow (false).
  void Function(bool sent)? onPostsSettled;

  DateTime Function() clock = DateTime.now;

  final Map<String, _Entry> _running = {};

  /// Finished passes whose upload has not taken over yet, oldest first. They
  /// stay in [_running]: Android refuses a new hold in the background, so a
  /// hold let go between two steps freezes the app until it is opened again.
  final Map<String, Timer> _handover = {};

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

  /// A large send's message is signed only once its pass is over, so until
  /// then nobody else knows of the post.
  bool get hasUnsentPost => _running.keys.any((k) => k.startsWith('pass:'));

  /// Runs [change] and reports when it settled the last unsent post.
  void _settling(void Function() change, {bool sent = false}) {
    final had = hasUnsentPost;
    change();
    if (had && !hasUnsentPost) _safely(() => onPostsSettled?.call(sent));
  }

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
      // A node that puts one upload off puts the next off too.
      if (state != 'waiting') _adoptQueued(except: fileId);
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
    _begin(key, fileName, percent, preparing: true);
  }

  /// A large send's pass ended, whatever its outcome.
  void onLargePassEnded(String key) => _end(key);

  /// Rust's `LargePass` event for the send [messageId]. Its end comes before
  /// the send's own outcome, so the hold waits for that: [onFileStored],
  /// [onLargeSendFailed], or neither within [handoverGrace].
  void onLargePassEvent({
    required String messageId,
    required String name,
    required BigInt sent,
    required BigInt total,
    required bool done,
  }) {
    final key = 'pass:$messageId';
    if (done) {
      if (_wiped || !_running.containsKey(key)) return onLargePassEnded(key);
      _handover[key]?.cancel();
      _handover[key] = Timer(handoverGrace, () => _end(key));
      return;
    }
    final percent = total > BigInt.zero
        ? (sent * BigInt.from(100) ~/ total).toInt().clamp(0, 100)
        : 0;
    onLargePass(key, name, percent);
  }

  /// The file [fileId] is stored here. When it is the one a finished pass
  /// made (Rust has it queued for our node), it takes the pass's hold over and
  /// keeps it until the upload ends, however late that starts.
  void onFileStored(String fileId) {
    if (_wiped || _handover.isEmpty || !_isQueued(fileId)) return;
    final key = _handover.keys.first;
    _handover.remove(key)!.cancel();
    // In the pass's place, so the notification stays on the oldest send.
    final entries = _running.entries.toList();
    _settling(sent: true, () {
      _running.clear();
      for (final e in entries) {
        _running.putIfAbsent(
            e.key == key ? fileId : e.key,
            () => e.key == key
                ? (_Entry(e.value.name, clock(), fromPass: true)
                  ..preparing = e.value.preparing
                  ..percent = e.value.percent)
                : e.value);
      }
    });
  }

  /// The large send [messageId] was refused: nothing follows its pass.
  void onLargeSendFailed(String messageId) => _end('pass:$messageId');

  /// Holds for the uploads waiting behind [except] before its own hold ends.
  void _adoptQueued({required String except}) {
    if (_running.length != 1 || !_running.containsKey(except)) return;
    final Map<String, String> waiting;
    try {
      waiting = {...?queuedFiles?.call()}..remove(except);
    } catch (_) {
      return;
    }
    for (final f in waiting.entries) {
      if (_declined.containsKey(f.key) || !_isQueued(f.key)) continue;
      _running[f.key] = _Entry(f.value, clock());
    }
  }

  /// Whether Rust says [fileId] is on its way to our node; no when it cannot
  /// be asked.
  bool _isQueued(String fileId) {
    final s = _ask([fileId])?[fileId];
    return s == 'queued' || s == 'uploading';
  }

  /// The person stopped the hold from the Task Manager (Android said so and
  /// already let go): what it held is not held again, a new upload is.
  void onStoppedByUser() {
    if (_wiped) return;
    final now = clock();
    for (final key in _running.keys) {
      _declined[key] = now;
    }
    _settling(_idle);
  }

  void _begin(
    String key,
    String fileName,
    int percent, {
    bool preparing = false,
    int sent = 0,
    int total = 0,
  }) {
    final now = clock();
    if (_declined.containsKey(key)) {
      _declined[key] = now;
      return;
    }
    final wasIdle = _running.isEmpty;
    final e = _running.putIfAbsent(key, () => _Entry(fileName, now));
    if (!e.fromPass) e.name = fileName;
    e
      ..preparing = preparing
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

  void _end(String key, {int sent = 0}) =>
      _settling(() => _letGo(key, sent: sent));

  void _letGo(String key, {required int sent}) {
    _declined.remove(key);
    _handover.remove(key)?.cancel();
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
    for (final t in _handover.values) {
      t.cancel();
    }
    _handover.clear();
    _shownKey = null;
    _doneSent = 0;
    if (_declined.isEmpty) {
      _timer?.cancel();
      _timer = null;
    }
  }

  KeepAliveView _view() {
    // A finished pass has nothing left to show while anything else runs.
    final first = _running.entries
        .firstWhere((e) => !_handover.containsKey(e.key),
            orElse: () => _running.entries.first)
        .value;
    var sent = _doneSent, total = _doneSent;
    for (final e in _running.values) {
      sent += e.sent;
      total += e.total;
    }
    return (
      name: first.name,
      percent: first.percent,
      preparing: first.preparing,
      sentBytes: sent,
      totalBytes: total,
    );
  }

  // Bytes move with every event; a post goes out only when the title, or a
  // percent the person or the scheduler sees, moved.
  static String _keyOf(KeepAliveView v) {
    final overall = v.totalBytes > 0 ? v.sentBytes * 100 ~/ v.totalBytes : 0;
    return '${v.name}\u0000${v.percent}\u0000${v.preparing}\u0000$overall';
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
    // Not reported: the socket closes on its own later, so what the wipe still
    // has to say (a destroy's receipt) gets out.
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
    queuedFiles = null;
    onPostsSettled = null;
    binding = const NoKeepAlive();
  }
}
