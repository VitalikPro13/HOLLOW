import 'package:firebase_core/firebase_core.dart';
import 'package:firebase_messaging/firebase_messaging.dart';
import 'package:flutter/foundation.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/core/push/fcm_api.dart';

/// The only file that may import firebase (guard: fdroid_variant_guard_test).
const FcmLink fcmLink = _FirebaseLink();

class _FirebaseLink implements FcmLink {
  const _FirebaseLink();

  // A getter, not a field: with no Firebase app (a phone without Play
  // services) it throws, and that must not stop UnifiedPush from starting.
  FirebaseMessaging get _messaging => FirebaseMessaging.instance;

  static FcmPush _push(RemoteMessage m) => FcmPush(m.messageId, m.data);

  @override
  bool get available => !kFdroidBuild;

  @override
  Future<void> init() => Firebase.initializeApp();

  @override
  Stream<FcmPush> get onMessageOpenedApp =>
      FirebaseMessaging.onMessageOpenedApp.map(_push);

  @override
  Stream<FcmPush> get onMessage => FirebaseMessaging.onMessage.map(_push);

  @override
  Stream<String> get onTokenRefresh => _messaging.onTokenRefresh;

  @override
  void onBackgroundMessage(Future<void> Function(Object message) handler) =>
      FirebaseMessaging.onBackgroundMessage(handler);

  @override
  Future<FcmPush> backgroundMessage(Object message) async {
    try {
      await init();
    } catch (_) {}
    return _push(message as RemoteMessage);
  }

  @override
  Future<bool> requestPermission() async {
    final settings = await _messaging.requestPermission(
      alert: true,
      badge: true,
      sound: true,
    );
    final status = settings.authorizationStatus;
    debugPrint('████ [HOLLOW-PUSH] Permission status: $status');
    return status == AuthorizationStatus.authorized ||
        status == AuthorizationStatus.provisional;
  }

  @override
  Future<String?> getToken() => _messaging.getToken();

  @override
  Future<void> deleteToken() => _messaging.deleteToken();

  @override
  Future<String?> getAPNSToken() => _messaging.getAPNSToken();

  @override
  Future<FcmPush?> getInitialMessage() async {
    final message = await _messaging.getInitialMessage();
    return message == null ? null : _push(message);
  }
}
