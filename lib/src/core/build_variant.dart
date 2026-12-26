import 'package:flutter_riverpod/flutter_riverpod.dart';

/// The F-Droid build: no Google service in it. `scripts/fdroid/prepare.sh`
/// makes the tree for it; the flag only tells Dart which one it runs in.
const bool kFdroidBuild = bool.fromEnvironment('HOLLOW_FDROID');

/// Whether this build searches the closed online catalogues: KLIPY's GIFs and
/// stickers, FrankerFaceZ's emotes, IGDB's games. F-Droid's does not; what
/// others send or wear from them still shows.
final onlineCatalogsProvider = Provider<bool>((_) => !kFdroidBuild);

/// Whether this build talks to Twitch, and to the shop that vouches for what
/// Twitch says. F-Droid's never does, not even over a connection an ordinary
/// build left behind; it still checks and shows other people's credentials,
/// which needs no request.
final twitchAvailableProvider = Provider<bool>((_) => !kFdroidBuild);
