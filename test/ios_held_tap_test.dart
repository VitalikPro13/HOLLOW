/// A banner tap must open its chat even when firebase_messaging loses it. The
/// plugin hands a tap to Dart through a one-slot channel buffer while the app
/// is held behind the screen or booting, so a foreground push that lands before
/// push init displaces it; and it never reports a tap on the push that
/// launched the process. The app keeps its own copy of every tap (AppDelegate,
/// `hollow/launch` `takeTaps`) and routes each FCM message id once.
library;

import 'dart:io';
import 'dart:ui' as ui;

import 'package:firebase_messaging/firebase_messaging.dart';
// The plugin's own channel handler, set here as its first touch sets it.
// ignore: depend_on_referenced_packages, implementation_imports
import 'package:firebase_messaging_platform_interface/src/method_channel/method_channel_messaging.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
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
    final sealed = fields['sealed'];
    if (sealed == null) return null;
    return {'type': 'wake', 'sender': sealed.replaceFirst('blob-', '')};
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const _firebase = 'plugins.flutter.io/firebase_messaging';
const _launch = MethodChannel(IosLaunchGate.channelName);

void _firebaseSends(String method, String id, String sealed) {
  final data = const StandardMethodCodec().encodeMethodCall(
    MethodCall(method, {
      'messageId': id,
      'data': {'sealed': sealed},
    }),
  );
  // What the engine does with a platform message no Dart handler took yet.
  ui.channelBuffers.push(_firebase, data, (_) {});
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));

  final opened = <String>[];
  var held = <Map<String, String>>[];

  setUp(() {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    opened.clear();
    api.asked.clear();
    held = [];
    PushNotificationService.registerOpenChatHandler(opened.add);
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_launch, (call) async {
          if (call.method != 'takeTaps') return null;
          final taken = held;
          held = [];
          return taken;
        });
  });

  tearDown(() {
    debugDefaultTargetPlatformOverride = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_launch, null);
  });

  test(
    'a tap a foreground push displaced from firebase still opens its chat',
    () async {
      // didReceiveNotificationResponse while Dart is held or booting, then
      // willPresentNotification for a DM that lands before push init.
      _firebaseSends('Messaging#onMessageOpenedApp', 'tap-1', 'blob-ann');
      _firebaseSends('Messaging#onMessage', 'later-dm', 'blob-bob');
      held = [
        {'gcm.message_id': 'tap-1', 'sealed': 'blob-ann'},
      ];

      // Push init, in its order: the tap listener, then the first touch.
      final firebaseTaps = <String?>[];
      final sub = FirebaseMessaging.onMessageOpenedApp.listen(
        (m) => firebaseTaps.add(m.messageId),
      );
      addTearDown(sub.cancel);
      FirebaseMessaging.onBackgroundMessage((_) async {});
      MethodChannelFirebaseMessaging.setMethodCallHandlers();
      await Future<void>.delayed(const Duration(milliseconds: 50));
      expect(firebaseTaps, isEmpty, reason: 'firebase lost it');

      await PushNotificationService.deliverHeldIosTaps();
      expect(opened, ['ann']);
      expect(api.asked, [true], reason: 'a tap only routes');
    },
  );

  test(
    'the launching push, whose tap firebase never reports, opens on resume',
    () async {
      held = [
        {'gcm.message_id': 'launch-1', 'sealed': 'blob-cat'},
      ];
      await PushNotificationService.deliverHeldIosTaps();
      expect(opened, ['cat']);
    },
  );

  test('a tap firebase also delivered opens its chat once', () async {
    await PushNotificationService.debugDeliverRemoteTap(
      const RemoteMessage(messageId: 'both-1', data: {'sealed': 'blob-dan'}),
    );
    held = [
      {'gcm.message_id': 'both-1', 'sealed': 'blob-dan'},
    ];
    await PushNotificationService.deliverHeldIosTaps();
    expect(opened, ['dan']);

    held = [
      {'gcm.message_id': 'both-2', 'sealed': 'blob-eve'},
    ];
    await PushNotificationService.deliverHeldIosTaps();
    await PushNotificationService.debugDeliverRemoteTap(
      const RemoteMessage(messageId: 'both-2', data: {'sealed': 'blob-eve'}),
    );
    expect(opened, ['dan', 'eve']);
  });

  test('a tap is taken once', () async {
    held = [
      {'gcm.message_id': 'once-1', 'sealed': 'blob-fay'},
    ];
    await PushNotificationService.deliverHeldIosTaps();
    await PushNotificationService.deliverHeldIosTaps();
    expect(opened, ['fay']);
  });

  test('off iOS nothing is asked', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    var asked = 0;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_launch, (call) async {
          asked++;
          return null;
        });
    await PushNotificationService.deliverHeldIosTaps();
    expect(asked, 0);
  });

  test('the app keeps its own copy of every remote banner tap', () {
    final src = File('ios/Runner/AppDelegate.swift').readAsStringSync();
    expect(src, contains('didReceive response: UNNotificationResponse'));
    expect(
      src,
      matches(
        RegExp(
          r'didReceive response: UNNotificationResponse[\s\S]{0,900}heldTaps\.append\(fields\)[\s\S]{0,200}completionHandler\(\)',
        ),
      ),
    );
    expect(
      src,
      matches(RegExp(r'"takeTaps"[\s\S]{0,80}foregroundBanners\.takeTaps\(\)')),
    );
  });
}
