/// The real Firebase link, against the plugin's own Dart side: what a push, a
/// tap and a background wake become once they leave the one file that may
/// import firebase. An F-Droid tree has no such link and drops this file
/// (`scripts/fdroid/prepare.sh`).
library;

import 'dart:ui' as ui;

import 'package:firebase_core/firebase_core.dart';
// ignore: depend_on_referenced_packages
import 'package:firebase_core_platform_interface/test.dart';
import 'package:firebase_messaging/firebase_messaging.dart';
// The plugin's own channel handler, set here as its first touch sets it.
// ignore: depend_on_referenced_packages, implementation_imports
import 'package:firebase_messaging_platform_interface/src/method_channel/method_channel_messaging.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/push/fcm_api.dart';
import 'package:hollow/src/core/push/fcm_link.dart';
import 'package:hollow/src/core/services/ios_launch_gate.dart';
import 'package:hollow/src/core/services/push_notification_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

/// Stands in for Rust's `open_push_wake`: a tap opens to the wake it sealed.
class _Api implements RustLibApi {
  final asked = <bool>[];

  @override
  Future<Map<String, String>?> crateApiPushOpenPushWake({
    required Map<String, String> fields,
    required bool tap,
  }) async {
    asked.add(tap);
    return {
      'type': 'wake',
      'sender': fields['sealed']!.replaceFirst('blob-', ''),
    };
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const _firebase = MethodChannel('plugins.flutter.io/firebase_messaging');
const _launch = MethodChannel(IosLaunchGate.channelName);

void _firebaseSends(String method, String id, String sealed) {
  final data = const StandardMethodCodec().encodeMethodCall(
    MethodCall(method, {
      'messageId': id,
      'data': {'sealed': sealed},
    }),
  );
  // What the engine does with a platform message no Dart handler took yet.
  ui.channelBuffers.push(_firebase.name, data, (_) {});
}

final _background = <FcmPush>[];

@pragma('vm:entry-point')
Future<void> _backgroundHandler(Object raw) async =>
    _background.add(await fcmLink.backgroundMessage(raw));

void main() {
  final binding = TestWidgetsFlutterBinding.ensureInitialized();
  final messenger = binding.defaultBinaryMessenger;
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  tearDown(() => debugDefaultTargetPlatformOverride = null);

  // First, before anything registers the plugin's channel handler.
  test(
    'a tap a foreground push displaced from firebase still opens its chat',
    () async {
      debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
      final opened = <String>[];
      PushNotificationService.registerOpenChatHandler(opened.add);
      // didReceiveNotificationResponse while Dart is held or booting, then
      // willPresentNotification for a DM that lands before push init.
      _firebaseSends('Messaging#onMessageOpenedApp', 'tap-1', 'blob-ann');
      _firebaseSends('Messaging#onMessage', 'later-dm', 'blob-bob');
      messenger.setMockMethodCallHandler(
        _launch,
        (call) async => [
          {'gcm.message_id': 'tap-1', 'sealed': 'blob-ann'},
        ],
      );
      addTearDown(() => messenger.setMockMethodCallHandler(_launch, null));

      // Push init, in its order: the tap listener, then the first touch.
      final firebaseTaps = <String?>[];
      final sub = fcmLink.onMessageOpenedApp.listen(
        (m) => firebaseTaps.add(m.id),
      );
      addTearDown(sub.cancel);
      fcmLink.onBackgroundMessage(_backgroundHandler);
      MethodChannelFirebaseMessaging.setMethodCallHandlers();
      await Future<void>.delayed(const Duration(milliseconds: 50));
      expect(firebaseTaps, isEmpty, reason: 'firebase lost it');

      await PushNotificationService.deliverHeldIosTaps();
      expect(opened, ['ann']);
      expect(api.asked, [true], reason: 'a tap only routes');
    },
  );

  test('a tap firebase queued reaches a listener set before the first touch',
      () async {
    messenger.setMockMethodCallHandler(_firebase, null);
    _firebase.setMethodCallHandler(null);
    _firebaseSends('Messaging#onMessageOpenedApp', 'tap-2', 'blob-cat');
    final taps = <FcmPush>[];
    final sub = fcmLink.onMessageOpenedApp.listen(taps.add);
    addTearDown(sub.cancel);
    MethodChannelFirebaseMessaging.setMethodCallHandlers();
    await Future<void>.delayed(const Duration(milliseconds: 50));
    expect(taps.single.id, 'tap-2');
    expect(taps.single.data, {'sealed': 'blob-cat'});
  });

  test('Android gets a handler it can call from an isolate of its own',
      () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    final calls = <MethodCall>[];
    messenger.setMockMethodCallHandler(_firebase, (call) async {
      calls.add(call);
      return null;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(_firebase, null));

    fcmLink.onBackgroundMessage(_backgroundHandler);
    await pumpEventQueue();

    final start = calls.singleWhere(
      (c) => c.method == 'Messaging#startBackgroundIsolate',
    );
    // The plugin's own lookup and cast, on the isolate's side.
    final handle = ui.CallbackHandle.fromRawHandle(
      (start.arguments as Map)['userCallbackHandle'] as int,
    );
    final handler = ui.PluginUtilities.getCallbackFromHandle(handle)!
        as Future<void> Function(RemoteMessage);
    await handler(
      const RemoteMessage(messageId: 'bg-1', data: {'sealed': 'blob-dan'}),
    );
    expect(_background.single.id, 'bg-1');
    expect(_background.single.data, {'sealed': 'blob-dan'});
  });

  test('init starts Firebase and the token calls reach it', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    setupFirebaseCoreMocks();
    var status = 1; // authorized
    final asked = <String>[];
    messenger.setMockMethodCallHandler(_firebase, (call) async {
      asked.add(call.method);
      return switch (call.method) {
        'Messaging#getToken' => {'token': 'tok-1'},
        'Messaging#requestPermission' => {'authorizationStatus': status},
        'Messaging#getInitialMessage' => {
            'messageId': 'cold-1',
            'data': {'sealed': 'blob-eve'},
          },
        _ => null,
      };
    });
    addTearDown(() => messenger.setMockMethodCallHandler(_firebase, null));

    expect(fcmLink.getToken, throwsA(isA<FirebaseException>()),
        reason: 'no Firebase app yet');
    await fcmLink.init();

    expect(Firebase.apps, hasLength(1));
    expect(fcmLink.available, isTrue);
    expect(await fcmLink.getToken(), 'tok-1');
    expect((await fcmLink.getInitialMessage())!.id, 'cold-1');
    await fcmLink.deleteToken();
    expect(asked, contains('Messaging#deleteToken'));

    // 1 authorized, 2 provisional; 0 denied, -1 not asked yet.
    for (final (code, allowed) in [(1, true), (2, true), (0, false), (-1, false)]) {
      status = code;
      expect(await fcmLink.requestPermission(), allowed, reason: '$code');
    }
  });
}
