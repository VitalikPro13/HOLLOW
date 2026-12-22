/// One banner per push. On iOS the Notification Service Extension posts the
/// banner of every push, so a wake the app itself handles may only REPLACE it
/// with fetched content, never add one; Android has no extension, so its wake
/// handler stays the one banner source and keeps its generic and name-only
/// fallbacks. Build 0.15.0 (67) showed two banners per push on an iPhone.
library;

import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications/flutter_local_notifications.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/hidden_notification.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/services/push_notification_service.dart';
import 'package:hollow/src/rust/api/identity.dart';
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/frb_generated.dart';

class _Api implements RustLibApi {
  bool fetchFails = true;

  /// What a fetch that worked hands back.
  List<FetchedMessage> fetched = const [];

  /// The channels this phone muted.
  Set<String> muted = const {};

  /// The channels Rust names no more: we may not see them now.
  Set<String> unseen = const {};
  bool adult = false;

  /// Every Rust call that reads the shared database or the wake itself.
  final reads = <String>[];

  @override
  Future<Map<String, String>?> crateApiPushOpenPushWake({
    required Map<String, String> fields,
    required bool tap,
  }) async {
    reads.add('openPushWake');
    return {'type': 'wake', 'sender': 'dev1'};
  }

  @override
  Future<bool> crateApiStorageHasIdentity() async => true;

  @override
  Future<bool> crateApiStorageHasPendingWipe() async => false;

  @override
  Future<ProtectionStatus>
  crateApiIdentityGetIdentityProtectionStatus() async => const ProtectionStatus(
    isEncrypted: true,
    hasPassword: false,
    hasOsKeychain: false,
    osKeychainAvailable: false,
  );

  @override
  Future<PushProfile?> crateApiNetworkGetPushProfile({
    required String peerId,
    required bool withAvatar,
  }) async {
    reads.add('getPushProfile');
    return const PushProfile(displayName: 'Ann', avatarPending: false);
  }

  @override
  Future<String> crateApiNetworkIdentityFor({required String peerId}) async =>
      'master1';

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      null;

  @override
  Future<PushChannelMeta?> crateApiNetworkGetPushChannelMeta({
    required String serverId,
    required String channelId,
  }) async => PushChannelMeta(
    serverName: 'Crew',
    channelName: unseen.contains(channelId)
        ? ''
        : (channelId == 'c1' ? 'general' : 'random'),
    notifLevel: muted.contains(channelId) ? 'nothing' : 'all',
    ageRestricted: adult,
  );

  @override
  Future<bool?> crateApiNetworkPushSenderKnown({
    required String peerId,
    String? serverId,
  }) async => true;

  @override
  Future<List<FetchedMessage>> crateApiNetworkStartFetchNode({
    required String senderPeerId,
    required int timeoutSecs,
    String? serverRoom,
  }) async {
    reads.add('startFetchNode');
    // What the woken iOS app meets: its own full node holds the device.
    if (fetchFails) {
      throw 'Full node is running, so the fetch node cannot start';
    }
    return fetched;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const _channel = MethodChannel('dexterous.com/flutter/local_notifications');

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));

  late Directory root;
  final shows = <Map<Object?, Object?>>[];

  void onPlatform(TargetPlatform platform) {
    debugDefaultTargetPlatformOverride = platform;
    FlutterLocalNotificationsPlatform.instance =
        platform == TargetPlatform.iOS
        ? IOSFlutterLocalNotificationsPlugin()
        : AndroidFlutterLocalNotificationsPlugin();
  }

  setUp(() {
    root = Directory.systemTemp.createTempSync('ios_push_wake_banner');
    pushDirOverride = '${root.path}/push';
    Directory(pushDirOverride!).createSync(recursive: true);
    overrideHollowDataDir('${root.path}/data');
    api.fetchFails = true;
    api.reads.clear();
    shows.clear();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, (call) async {
          if (call.method == 'show') {
            shows.add(call.arguments as Map<Object?, Object?>);
            return null;
          }
          return true;
        });
  });

  tearDown(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, null);
    debugDefaultTargetPlatformOverride = null;
    pushDirOverride = null;
    root.deleteSync(recursive: true);
  });

  group('a Firebase wake', () {
    test('iOS reads nothing and posts nothing: the extension owns it', () async {
      onPlatform(TargetPlatform.iOS);
      await firebaseWake(const {'sealed': 'blob'});
      expect(api.reads, isEmpty);
      expect(shows, isEmpty);
    });

    test('Android opens it and posts the one banner', () async {
      onPlatform(TargetPlatform.android);
      await firebaseWake(const {'sealed': 'blob'});
      expect(api.reads, contains('openPushWake'));
      expect(api.reads, contains('startFetchNode'));
      expect(shows, hasLength(1));
    });
  });

  test('a banner tap is listened for before Firebase delivers queued calls', () {
    final src = File(
      'lib/src/core/services/push_notification_service.dart',
    ).readAsStringSync();
    final listen = src.indexOf(
      'FirebaseMessaging.onMessageOpenedApp.listen(_deliverFromRemote)',
    );
    final register = src.indexOf(
      'FirebaseMessaging.onBackgroundMessage(_firebaseBackgroundHandler)',
    );
    expect(listen, isNonNegative);
    expect(register, isNonNegative);
    expect(listen, lessThan(register));
  });

  group('a wake that names no sender', () {
    test('iOS posts nothing: the extension already showed this push', () async {
      onPlatform(TargetPlatform.iOS);
      await handlePushWake(const {'type': 'wake'});
      expect(shows, isEmpty);
    });

    test('Android posts its one generic banner', () async {
      onPlatform(TargetPlatform.android);
      await handlePushWake(const {'type': 'wake'});
      expect(shows, hasLength(1));
      expect(shows.single['title'], kHiddenNotificationTitle);
    });
  });

  group('a DM wake whose fetch cannot run', () {
    test('iOS posts nothing, even for a sender it knows', () async {
      onPlatform(TargetPlatform.iOS);
      await handlePushWake(const {'type': 'wake', 'sender': 'dev1'});
      expect(shows, isEmpty);
    });

    test('Android names the sender it knows', () async {
      onPlatform(TargetPlatform.android);
      await handlePushWake(const {'type': 'wake', 'sender': 'dev1'});
      expect(shows, hasLength(1));
      expect(shows.single['title'], 'Ann');
    });
  });

  // The relay wakes a phone for any frame it holds for it, and Rust drops a
  // message the phone already has: an empty answer is nothing new, never a
  // "Sent you a message" for a message already read.
  test('a DM wake whose fetch answers nothing new posts nothing', () async {
    onPlatform(TargetPlatform.android);
    api.fetchFails = false;
    await handlePushWake(const {'type': 'wake', 'sender': 'dev1'});
    expect(api.reads, contains('startFetchNode'));
    expect(shows, isEmpty);
  });

  // The relay may push a busy server once more for posts the first push's fetch
  // already took: the second fetch finds an empty room.
  group('a channel wake', () {
    const wake = {
      'type': 'channel_wake',
      'sender': 'dev1',
      'server': 's1',
      'channel': 'c1',
      'mention': '0',
    };

    test('whose fetch answers nothing new posts nothing', () async {
      onPlatform(TargetPlatform.android);
      api.fetchFails = false;
      await handlePushWake(wake);
      expect(api.reads, contains('startFetchNode'));
      expect(shows, isEmpty);
    });

    test('whose fetch read a post shows it', () async {
      onPlatform(TargetPlatform.android);
      api.fetchFails = false;
      api.fetched = const [
        FetchedMessage(
          fromPeer: 'dev1',
          text: 'hello crew',
          timestamp: 1,
          messageId: 'm1',
          serverId: 's1',
          channelId: 'c1',
        ),
      ];
      addTearDown(() => api.fetched = const []);
      await handlePushWake(wake);
      expect(shows, isNotEmpty);
      expect(shows.first['body'], 'Ann: hello crew');
    });

    FetchedMessage post(String channel, String text) => FetchedMessage(
      fromPeer: 'dev1',
      text: text,
      timestamp: 1,
      messageId: text,
      serverId: 's1',
      channelId: channel,
    );

    // One push stands in for every post the relay held in the server, and the
    // fetch takes them all.
    test('gives every channel its fetch read a post in a banner', () async {
      onPlatform(TargetPlatform.android);
      api.fetchFails = false;
      api.fetched = [post('c1', 'hello crew'), post('c2', '@me look')];
      addTearDown(() => api.fetched = const []);
      await handlePushWake(wake);
      final titles = shows.map((s) => s['title']);
      expect(titles, contains('Crew • #general'));
      expect(titles, contains('Crew • #random'));
      expect(shows.map((s) => s['body']), contains('Ann: @me look'));
    });

    test('for a channel muted here still shows the others', () async {
      onPlatform(TargetPlatform.android);
      api.fetchFails = false;
      api.muted = {'c1'};
      api.fetched = [post('c2', '@me look')];
      addTearDown(() {
        api.fetched = const [];
        api.muted = const {};
      });
      await handlePushWake(wake);
      expect(api.reads, contains('startFetchNode'));
      final titles = shows.map((s) => s['title']);
      expect(titles, contains('Crew • #random'));
      expect(titles, isNot(contains('Crew • #general')));
    });

    test('for a channel muted here whose fetch fails posts nothing', () async {
      onPlatform(TargetPlatform.android);
      api.muted = {'c1'};
      addTearDown(() => api.muted = const {});
      await handlePushWake(wake);
      expect(shows, isEmpty);
    });

    // Rust's last entry when it read some posts and not others.
    const unread = FetchedMessage(
      fromPeer: '',
      text: '',
      timestamp: 0,
      messageId: '',
      serverId: 's1',
    );

    test('whose fetch could not read every post says there are more', () async {
      onPlatform(TargetPlatform.android);
      api.fetchFails = false;
      api.fetched = [post('c1', 'hello crew'), unread];
      addTearDown(() => api.fetched = const []);
      await handlePushWake(wake);
      final more = shows.singleWhere((s) => s['title'] == 'Crew');
      expect(more['body'], 'New channel messages');
      expect((more['platformSpecifics'] as Map)['silent'], isTrue);
      expect(more['payload'], isNot(contains('c1')));
      expect(shows.map((s) => s['title']), contains('Crew • #general'));
      expect(more['id'], isNot(shows.first['id']));
    });

    test('whose unread posts are all that is left to show still sounds', () async {
      onPlatform(TargetPlatform.android);
      api.fetchFails = false;
      api.muted = {'c1'};
      api.fetched = [post('c1', 'hello crew'), unread];
      addTearDown(() {
        api.fetched = const [];
        api.muted = const {};
        api.adult = false;
      });
      await handlePushWake(wake);
      final more = shows.singleWhere((s) => s['title'] == 'Crew');
      expect((more['platformSpecifics'] as Map)['silent'], isFalse);

      // An 18+ server with nothing shown of it names nothing at all.
      shows.clear();
      api.adult = true;
      await handlePushWake(wake);
      expect(shows, isEmpty);
    });

    test('for a channel we may not see names the server alone', () async {
      onPlatform(TargetPlatform.android);
      api.unseen = {'c1'};
      addTearDown(() => api.unseen = const {});
      await handlePushWake(wake);
      expect(shows, hasLength(1));
      expect(shows.single['title'], 'Crew');
      expect(shows.single['body'], 'Ann sent a message');
    });

    test('whose fetch fails posts its one banner', () async {
      onPlatform(TargetPlatform.android);
      await handlePushWake(wake);
      expect(api.reads, contains('startFetchNode'));
      expect(shows, hasLength(1));
      expect(shows.single['title'], contains('#general'));
    });
  });

  // A banner that told of another channel stays through later wakes, so opening the
  // channel has to end it; Android's own word of unread posts goes the same way.
  test('opening a channel clears its banners', () async {
    final threads = <Object?>[], cancelled = <Object?>[];
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    const group = MethodChannel('hollow/app_group');
    messenger.setMockMethodCallHandler(group, (call) async {
      if (call.method == 'removeDeliveredInThreads') threads.add(call.arguments);
      return null;
    });
    messenger.setMockMethodCallHandler(_channel, (call) async {
      if (call.method == 'cancel') {
        final args = call.arguments;
        cancelled.add(args is Map ? args['id'] : args);
      }
      return null;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(group, null));
    onPlatform(TargetPlatform.iOS);
    await dismissChannelNotification('s1', 'c1');
    expect(threads, [
      ['s1:c1'],
    ]);
    onPlatform(TargetPlatform.android);
    threads.clear();
    cancelled.clear();
    await dismissChannelNotification('s1', 'c1');
    expect(threads, isEmpty);
    expect(cancelled, hasLength(2), reason: 'its own, and the one with no channel');
    expect(cancelled.toSet(), hasLength(2));
  });

  test(
    'a wake in a process that resolved its data folder keeps it',
    () async {
      // iOS runs the wake in the app's own isolate, whose folder is the App
      // Group copy the extension shares; resolving again picked the private one.
      var resolved = 0;
      pushWakeDataDirInit = () async => resolved++;
      addTearDown(() => pushWakeDataDirInit = initHollowDataDir);
      onPlatform(TargetPlatform.iOS);
      await handlePushWake(const {'type': 'wake', 'sender': 'dev1'});
      expect(resolved, 0);
      expect(hollowDataDir, '${root.path}/data');
    },
  );

  test('a fresh push isolate still resolves its data folder', () async {
    var resolved = 0;
    pushWakeDataDirInit = () async {
      resolved++;
      overrideHollowDataDir('${root.path}/data');
    };
    addTearDown(() => pushWakeDataDirInit = initHollowDataDir);
    forgetHollowDataDirForTest();
    onPlatform(TargetPlatform.android);
    await handlePushWake(const {'type': 'wake', 'sender': 'dev1'});
    expect(resolved, greaterThan(0));
  });
}
