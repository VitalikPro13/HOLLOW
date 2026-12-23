// The banner a running phone app posts for a channel message while it is off screen
// (#137, path 37). It prints the channel's name on a lock screen, so it is followed from
// the message to the very call that hands it to Android or iOS.
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart' show AppLifecycleState;
import 'package:flutter_local_notifications/flutter_local_notifications.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/hidden_notification.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/services/push_notification_service.dart';
import 'package:hollow/src/rust/api/identity.dart' show ProtectionStatus;

import 'helpers/nsfw_world.dart';
import 'helpers/optin_server.dart';
import 'helpers/test_data.dart';

class _Phone extends OptinServer {
  _Phone() : super(role: 'owner') {
    channel('general', 'general');
    channel('dark', 'after-dark');
  }

  @override
  Future<bool> crateApiStorageHasIdentity() async => true;
  @override
  Future<bool> crateApiStorageHasPendingWipe() async => false;
  @override
  Future<ProtectionStatus>
      crateApiIdentityGetIdentityProtectionStatus() async =>
          const ProtectionStatus(
              isEncrypted: true,
              hasPassword: false,
              hasOsKeychain: false,
              osKeychainAvailable: false);
}

/// The real way out of the app, off a phone.
class _PhoneSink extends OsNotificationSink {
  const _PhoneSink();
  @override
  bool get isMobile => true;
  @override
  Future<void> withdrawChannel(String serverId, String channelId) async {}
}

const _channel = MethodChannel('dexterous.com/flutter/local_notifications');

void main() {
  late Directory root;
  final shows = <Map<Object?, Object?>>[];

  setUp(() {
    root = Directory.systemTemp.createTempSync('nsfw_phone_banner');
    pushDirOverride = '${root.path}/push';
    Directory(pushDirOverride!).createSync(recursive: true);
    overrideHollowDataDir('${root.path}/data');
    debugBannersOnPhone = true;
    debugServerAgeHiddenNow = (_) async => false;
    shows.clear();
  });

  tearDown(() {
    debugBannersOnPhone = false;
    debugServerAgeHiddenNow = null;
    pushDirOverride = null;
    root.deleteSync(recursive: true);
  });

  for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
    group(platform.name, () {
      /// Posts a message in #after-dark to an app off screen; the banners that left it.
      Future<List<Map<Object?, Object?>>> banners(WidgetTester tester,
          {bool marked = true,
          bool shown = false,
          bool unread = false,
          bool lateMark = false,
          bool mention = true}) async {
        debugDefaultTargetPlatformOverride = platform;
        FlutterLocalNotificationsPlatform.instance =
            platform == TargetPlatform.iOS
                ? IOSFlutterLocalNotificationsPlugin()
                : AndroidFlutterLocalNotificationsPlugin();
        tester.binding.defaultBinaryMessenger
            .setMockMethodCallHandler(_channel, (call) async {
          if (call.method != 'show') return true;
          shows.add(call.arguments as Map<Object?, Object?>);
          return null;
        });
        final server = _Phone()..showsNsfw = shown;
        if (marked && !lateMark) server.marked.add('dark');
        final w = World.over(server)
          ..overrides = [
            osNotificationSinkProvider.overrideWithValue(const _PhoneSink()),
            appLifecycleProvider.overrideWith((_) => AppLifecycleState.paused),
          ];
        await w.open(mode: AgeGateMode.phoneRemote);
        // Rust knows of the mark; nothing here has heard of it.
        if (lateMark) server.marked.add('dark');
        if (unread) server.failHidden = true;
        // The files of the banner lines need real time.
        await tester.runAsync(() async {
          w.event(message('dark'));
          await Future<void>.delayed(const Duration(milliseconds: 600));
        });
        w.c.dispose();
        await tester.pump(const Duration(minutes: 1));
        tester.binding.defaultBinaryMessenger
            .setMockMethodCallHandler(_channel, null);
        debugDefaultTargetPlatformOverride = null;
        return List.of(shows);
      }

      String said(List<Map<Object?, Object?>> shows) => shows.join('\n');

      testWidgets('path 37: an ordinary channel is named', (tester) async {
        final got = await banners(tester, marked: false);
        expect(got, hasLength(1));
        expect(got.single['title'], contains('#after-dark'));
        expect(got.single['body'], contains('@everyone hi'));
      });

      testWidgets('path 37: a hidden one posts nothing, a mention too', (tester) async {
        expect(await banners(tester), isEmpty);
      });

      testWidgets('path 37: one marked a moment ago posts nothing, on the word of Rust',
          (tester) async {
        expect(await banners(tester, lateMark: true), isEmpty);
      });

      testWidgets('path 37: one the person chose to see is named', (tester) async {
        expect(said(await banners(tester, shown: true)), contains('#after-dark'));
      });

      testWidgets('path 37: a mark that will not read gives the banner that names nothing',
          (tester) async {
        final got = await banners(tester, marked: false, unread: true);
        expect(got, hasLength(1));
        expect((got.single['title'], got.single['body']),
            (kHiddenNotificationTitle, kHiddenNotificationBody));
        expect(said(got), isNot(contains('after-dark')));
        expect(said(got), isNot(contains(testServers[kServerId1]!.name)));
      });
    });
  }
}
