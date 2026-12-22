import 'dart:async';

import 'package:flutter/widgets.dart';

/// How often the heartbeat is rewritten while the app is on screen; the iOS
/// extension trusts one younger than 10 s (`appIsActive`), two beats.
const kIosPushHeartbeatEvery = Duration(seconds: 5);

/// Tells the iOS Notification Service Extension that the app is on screen, so a
/// push that lands meanwhile fetches nothing and files a quiet entry: the live
/// node already has what it is for. Written once at a return, it went stale 12 s
/// in, and a wake the app had already shown came back as a banner once it closed.
///
/// Only `resumed` beats: the app switcher is `inactive`, and a swipe from there
/// ends the app with no later turn to clear the mark, which would then hide a
/// real message from the extension until it aged out.
class IosPushHeartbeat {
  IosPushHeartbeat({required this.touch, required this.clear});

  final Future<void> Function() touch;
  final Future<void> Function() clear;
  Timer? _timer;
  bool _shown = false;

  /// Writes and clears land in the order they were asked: a write in flight
  /// when the app leaves can never land after the clear.
  Future<void>? _queue;

  void onLifecycle(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) {
      if (_shown) return;
      _shown = true;
      _beat();
      _timer = Timer.periodic(kIosPushHeartbeatEvery, (_) => _beat());
      return;
    }
    if (!_shown) return;
    stop();
    _run(clear);
  }

  void stop() {
    _shown = false;
    _timer?.cancel();
    _timer = null;
  }

  void _beat() => _run(touch);

  void _run(Future<void> Function() op) {
    _queue = (_queue ?? Future<void>.value()).then((_) => op()).catchError((Object _) {});
  }
}
