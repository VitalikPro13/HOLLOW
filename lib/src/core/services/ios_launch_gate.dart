import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

/// Holds the app's start while iOS has launched it behind the screen.
///
/// A push wakes a dead app this way (`content-available`), but the Notification
/// Service Extension already shows and stores that push. A boot there started
/// the node, joined the relay as an on-screen session, posted a second banner,
/// and was frozen holding the shared database's lock, which iOS punishes by
/// ending the app (RUNNINGBOARD 0xdead10cc). So nothing boots until the person
/// opens the app.
abstract final class IosLaunchGate {
  static const channelName = 'hollow/launch';

  /// How often the state is asked again; a lifecycle change asks at once.
  static const kPoll = Duration(milliseconds: 500);

  /// The last ask got no answer (the channel is not registered, as when the
  /// root view is not a FlutterViewController): the app booted ungated.
  static bool unanswered = false;

  /// Returns once the app is on screen: at once off iOS, when it already is, or
  /// when the platform cannot say (the boot then runs as it always did). The
  /// time it held, null when it did not wait.
  static Future<Duration?> waitUntilOnScreen({
    bool? ios,
    Future<bool> Function()? behindScreen,
    Duration poll = kPoll,
  }) async {
    if (!(ios ?? Platform.isIOS)) return null;
    final ask = behindScreen ?? _askNative;
    if (!await _behind(ask)) return null;

    final held = Stopwatch()..start();
    final shown = Completer<void>();
    Future<void> check() async {
      if (shown.isCompleted) return;
      if (!await _behind(ask) && !shown.isCompleted) shown.complete();
    }

    final observer = _LifecycleObserver(check);
    final binding = WidgetsBinding.instance;
    binding.addObserver(observer);
    final timer = Timer.periodic(poll, (_) => check());
    try {
      await shown.future;
    } finally {
      timer.cancel();
      binding.removeObserver(observer);
    }
    return held.elapsed;
  }

  static Future<bool> _behind(Future<bool> Function() ask) async {
    try {
      final behind = await ask();
      unanswered = false;
      return behind;
    } catch (_) {
      unanswered = true;
      return false;
    }
  }

  static Future<bool> _askNative() async =>
      await const MethodChannel(
        channelName,
      ).invokeMethod<bool>('behindScreen') ??
      false;
}

class _LifecycleObserver with WidgetsBindingObserver {
  _LifecycleObserver(this.onChange);

  final Future<void> Function() onChange;

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    onChange();
  }
}
