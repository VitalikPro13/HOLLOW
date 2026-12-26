/// A push as Google's library handed it over, in Hollow's own type.
class FcmPush {
  const FcmPush(this.id, this.data);

  /// The FCM message id.
  final String? id;
  final Map<String, dynamic> data;
}

/// Everything Hollow asks of Firebase. `fcm_link.dart` answers with the real
/// library and `fcm_link_fdroid.dart` with nothing, so an F-Droid build drops
/// the firebase packages by swapping that one file.
///
/// With no Firebase app (a phone without Play services) the token calls and
/// [onTokenRefresh] throw synchronously.
abstract interface class FcmLink {
  /// Whether Google can wake this build at all.
  bool get available;

  /// Required once per process before anything else here.
  Future<void> init();

  /// Taps on a banner while the app was away. Listened before
  /// [onBackgroundMessage] registers, which releases the queued ones.
  Stream<FcmPush> get onMessageOpenedApp;

  Stream<FcmPush> get onMessage;
  Stream<String> get onTokenRefresh;

  /// [handler] must be a top-level function: Firebase stores its name and
  /// library and calls it in an isolate of its own, app dead or alive.
  void onBackgroundMessage(Future<void> Function(Object message) handler);

  /// Reads what the background handler was called with, in its isolate.
  Future<FcmPush> backgroundMessage(Object message);

  /// Whether the person lets this app show notifications.
  Future<bool> requestPermission();

  Future<String?> getToken();
  Future<void> deleteToken();
  Future<String?> getAPNSToken();

  /// The tap that launched the app, once.
  Future<FcmPush?> getInitialMessage();
}
