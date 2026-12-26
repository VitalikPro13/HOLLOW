import 'package:hollow/src/core/push/fcm_api.dart';

/// No Google in this build: `scripts/fdroid/prepare.sh` puts this file in the
/// place of `fcm_link.dart`.
const FcmLink fcmLink = _NoFcm();

class _NoFcm implements FcmLink {
  const _NoFcm();

  @override
  bool get available => false;

  @override
  Future<void> init() async {}

  @override
  Stream<FcmPush> get onMessageOpenedApp => const Stream.empty();

  @override
  Stream<FcmPush> get onMessage => const Stream.empty();

  @override
  Stream<String> get onTokenRefresh => const Stream.empty();

  @override
  void onBackgroundMessage(Future<void> Function(Object message) handler) {}

  @override
  Future<FcmPush> backgroundMessage(Object message) async =>
      const FcmPush(null, {});

  @override
  Future<bool> requestPermission() async => false;

  @override
  Future<String?> getToken() async => null;

  @override
  Future<void> deleteToken() async {}

  @override
  Future<String?> getAPNSToken() async => null;

  @override
  Future<FcmPush?> getInitialMessage() async => null;
}
