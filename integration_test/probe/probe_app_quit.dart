import 'dart:async';
import 'dart:io';

import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/dialogs/storage_node_exit_guard.dart';

/// `{"op":"app_quit"}`: the desktop quit (tray Quit, or the close button with
/// minimize-to-tray off) as `main.dart` runs it, which the probe's entrypoint
/// never wires: the storage guard asks first, and only "Quit anyway" (or no
/// warning) ends the process. Not awaited, so the scenario can tap the dialog.
String probeAppQuit() {
  unawaited(() async {
    final go = await confirmExitWhileStorageBusy(
        hollowNavigatorKey.currentContext,
        restart: false);
    if (!go) return;
    try {
      await network_api.notifyShutdown();
      await Future<void>.delayed(const Duration(milliseconds: 200));
    } catch (_) {}
    exit(0);
  }());
  return 'quit asked';
}
