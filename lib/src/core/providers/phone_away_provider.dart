import 'dart:io' show Platform;

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';

/// Whether this phone is locked or shows something else than Hollow: what our
/// camera asks (R-ME-30). Always false on a computer.
final phoneAwayProvider =
    NotifierProvider<PhoneAway, bool>(PhoneAway.new);

/// Away begins once Hollow is off the screen and ends only at `resumed`:
/// `inactive` alone (a system prompt, the notification shade, the app switcher)
/// changes nothing, and on the way back it comes before the person sees Hollow.
class PhoneAway extends Notifier<bool> {
  /// Lets host tests be a phone.
  @visibleForTesting
  static bool? debugPhone;

  @override
  bool build() {
    if (!(debugPhone ?? (Platform.isAndroid || Platform.isIOS))) return false;
    // Listened to, not watched: a phone behind the screen draws no frame, and a
    // watching provider would wait for one.
    ref.listen(appLifecycleProvider,
        (_, life) => state = _judge(life, before: state));
    return _judge(ref.read(appLifecycleProvider), before: false);
  }

  static bool _judge(AppLifecycleState life, {required bool before}) =>
      switch (life) {
        AppLifecycleState.resumed => false,
        AppLifecycleState.inactive => before,
        AppLifecycleState.hidden ||
        AppLifecycleState.paused ||
        AppLifecycleState.detached =>
          true,
      };
}

/// Counts the times our camera did not come back with the person. The shell
/// says so, as after a press on Camera that found none.
final cameraStayedOffProvider =
    NotifierProvider<CameraStayedOff, int>(CameraStayedOff.new);

class CameraStayedOff extends Notifier<int> {
  @override
  int build() => 0;

  void tell() => state++;
}
