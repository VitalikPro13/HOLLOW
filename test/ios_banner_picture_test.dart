/// iOS DM banners the app posts itself carry the sender's picture the way
/// Android's large icon does: a fresh file per banner holding only the PNG Rust
/// drew (never a peer's bytes), and a picture that fails never costs the banner.
library;

import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications/flutter_local_notifications.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/hidden_notification.dart';
import 'package:hollow/src/core/services/push_notification_service.dart';
import 'package:hollow/src/rust/api/identity.dart';
import 'package:hollow/src/rust/frb_generated.dart';

class _Api implements RustLibApi {
  bool locked = false;

  /// How many identity checks still find one; a wipe lands after the last.
  int identityChecksLeft = 1 << 30;

  @override
  Future<bool> crateApiStorageHasIdentity() async => identityChecksLeft-- > 0;

  @override
  Future<bool> crateApiStorageHasPendingWipe() async => false;

  @override
  Future<ProtectionStatus>
  crateApiIdentityGetIdentityProtectionStatus() async => ProtectionStatus(
    isEncrypted: true,
    hasPassword: locked,
    hasOsKeychain: false,
    osKeychainAvailable: false,
  );

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const _channel = MethodChannel('dexterous.com/flutter/local_notifications');

/// The PNG signature plus a body; nothing in the test decodes it.
final _png = Uint8List.fromList([
  0x89,
  0x50,
  0x4E,
  0x47,
  0x0D,
  0x0A,
  0x1A,
  0x0A,
  0,
  0,
  0,
  13,
  1,
  2,
  3,
]);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));

  late Directory root;
  late Directory pictures;
  final shows = <Map<Object?, Object?>>[];
  final attempts = <Map<Object?, Object?>>[];
  final cancels = <Object?>[];
  var refuseAttachments = false;

  setUp(() {
    root = Directory.systemTemp.createTempSync('ios_banner_picture');
    pictures = Directory('${root.path}/pictures');
    pushDirOverride = '${root.path}/push';
    bannerPictureDirOverride = pictures.path;
    api.locked = false;
    api.identityChecksLeft = 1 << 30;
    shows.clear();
    attempts.clear();
    cancels.clear();
    refuseAttachments = false;
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    FlutterLocalNotificationsPlatform.instance =
        IOSFlutterLocalNotificationsPlugin();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, (call) async {
          if (call.method == 'cancel') {
            cancels.add(call.arguments); // iOS sends the bare id
          }
          if (call.method != 'show') return true;
          final args = call.arguments as Map<Object?, Object?>;
          attempts.add(args);
          final specifics = args['platformSpecifics'] as Map<Object?, Object?>?;
          final attachments = specifics?['attachments'] as List<Object?>?;
          // What UNNotificationAttachment's error does to the plugin's post.
          if (refuseAttachments &&
              attachments != null &&
              attachments.isNotEmpty) {
            throw PlatformException(code: 'Error 100');
          }
          shows.add(args);
          return null;
        });
  });

  tearDown(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, null);
    debugDefaultTargetPlatformOverride = null;
    pushDirOverride = null;
    bannerPictureDirOverride = null;
    root.deleteSync(recursive: true);
  });

  List<Map<Object?, Object?>> attachmentsOf(Map<Object?, Object?> show) {
    final specifics = show['platformSpecifics'] as Map<Object?, Object?>?;
    final list = specifics?['attachments'] as List<Object?>?;
    return [for (final a in list ?? const []) a as Map<Object?, Object?>];
  }

  List<File> picturesOnDisk() => pictures.existsSync()
      ? pictures.listSync().whereType<File>().toList()
      : <File>[];

  Future<void> post(Uint8List? avatar) => showDmBannerForTest(
    sender: 'master1',
    title: 'Ann',
    body: 'hi',
    avatarBytes: avatar,
  );

  test(
    'an iOS DM banner carries the drawn PNG as one fresh attachment',
    () async {
      await post(_png);
      expect(shows, hasLength(1));
      final attached = attachmentsOf(shows.single);
      expect(attached, hasLength(1));
      expect(attached.single['identifier'], 'avatar');
      final path = attached.single['filePath'] as String;
      expect(path, startsWith(pictures.path));
      expect(path, endsWith('.png'));
      expect(File(path).readAsBytesSync(), _png);
      expect(shows.single['title'], 'Ann');
      expect(shows.single['payload'], 'master1');
    },
  );

  test(
    'every banner gets its own copy, since iOS moves the file it attaches',
    () async {
      await post(_png);
      await post(_png);
      final paths = [
        for (final s in shows) attachmentsOf(s).single['filePath'] as String,
      ];
      expect(paths.toSet(), hasLength(2));
    },
  );

  test(
    'bytes that are not a PNG attach and write nothing, the banner still shows',
    () async {
      await post(Uint8List.fromList([0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4, 5]));
      expect(shows, hasLength(1));
      expect(attachmentsOf(shows.single), isEmpty);
      expect(picturesOnDisk(), isEmpty);
    },
  );

  test('no picture: a banner without an attachment', () async {
    await post(null);
    await post(Uint8List(0));
    expect(shows, hasLength(2));
    expect(shows.every((s) => attachmentsOf(s).isEmpty), isTrue);
    expect(picturesOnDisk(), isEmpty);
  });

  test('App Lock: the neutral banner, no picture written', () async {
    api.locked = true;
    await post(_png);
    expect(shows, hasLength(1));
    expect(shows.single['title'], kHiddenNotificationTitle);
    expect(attachmentsOf(shows.single), isEmpty);
    expect(picturesOnDisk(), isEmpty);
  });

  test(
    'a picture iOS refuses still posts the banner, and its copy goes',
    () async {
      refuseAttachments = true;
      await post(_png);
      expect(shows, hasLength(1));
      expect(attachmentsOf(shows.single), isEmpty);
      expect(shows.single['title'], 'Ann');
      expect(picturesOnDisk(), isEmpty);
    },
  );

  test('a picture that cannot be written still posts the banner', () async {
    // A FILE where the picture folder should be: every write fails.
    root.createSync(recursive: true);
    File(pictures.path).writeAsStringSync('x');
    await post(_png);
    expect(shows, hasLength(1));
    expect(attachmentsOf(shows.single), isEmpty);
  });

  test('leftovers past the cutoff are swept, a fresh copy stays', () async {
    pictures.createSync(recursive: true);
    final old = File('${pictures.path}/old.png')..writeAsBytesSync(_png);
    old.setLastModifiedSync(
      DateTime.now().subtract(kBannerPictureLeftoverAge * 2),
    );
    final fresh = File('${pictures.path}/fresh.png')..writeAsBytesSync(_png);
    await post(_png);
    expect(old.existsSync(), isFalse);
    expect(fresh.existsSync(), isTrue);
  });

  test('Android keeps its large icon and writes no picture file', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    FlutterLocalNotificationsPlatform.instance =
        AndroidFlutterLocalNotificationsPlugin();
    await post(_png);
    expect(shows, isNotEmpty);
    final specifics = shows.first['platformSpecifics'] as Map<Object?, Object?>;
    expect(specifics['largeIcon'], _png);
    expect(picturesOnDisk(), isEmpty);
  });

  bool? presentSoundOf(Map<Object?, Object?> show) =>
      (show['platformSpecifics'] as Map<Object?, Object?>)['presentSound']
          as bool?;

  test('the re-post without a refused picture keeps the silent flag', () async {
    refuseAttachments = true;
    await showDmBannerForTest(
      sender: 'master1',
      title: 'Ann',
      body: 'hi',
      avatarBytes: _png,
      silent: true,
    );
    expect(attempts, hasLength(2));
    expect(attachmentsOf(attempts.first), hasLength(1));
    expect(presentSoundOf(attempts.first), isFalse);
    expect(attachmentsOf(attempts.last), isEmpty);
    expect(presentSoundOf(attempts.last), isFalse);
  });

  test(
    'a wipe while the picture is written: nothing posts, the copy goes',
    () async {
      // The check at the top finds the identity; the next one, after the
      // write, does not.
      api.identityChecksLeft = 1;
      await post(_png);
      expect(attempts, isEmpty);
      expect(picturesOnDisk(), isEmpty);
    },
  );

  test('a wipe during the post takes the banner back', () async {
    api.identityChecksLeft = 2;
    await post(_png);
    expect(shows, hasLength(1));
    expect(cancels, ['master1'.hashCode]);
  });

  test(
    'a picture written before the NSE banner went is the one attached',
    () async {
      final path = await prepareBannerPictureForTest(_png);
      expect(path, isNotNull);
      await showDmBannerForTest(
        sender: 'master1',
        title: 'Ann',
        body: 'hi',
        avatarBytes: _png,
        prepared: (path: path),
      );
      expect(attachmentsOf(shows.single).single['filePath'], path);
      expect(picturesOnDisk(), hasLength(1));
    },
  );

  test('a prepared copy goes when no banner names the sender', () async {
    api.locked = true;
    final locked = await prepareBannerPictureForTest(_png);
    await showDmBannerForTest(
      sender: 'master1',
      title: 'Ann',
      body: 'hi',
      prepared: (path: locked),
    );
    api.locked = false;
    api.identityChecksLeft = 0;
    final wiped = await prepareBannerPictureForTest(_png);
    await showDmBannerForTest(
      sender: 'master1',
      title: 'Ann',
      body: 'hi',
      prepared: (path: wiped),
    );
    expect(picturesOnDisk(), isEmpty);
    expect(attachmentsOf(shows.single), isEmpty);
  });

  test('a copy gone before the post: the banner shows without it', () async {
    final path = await prepareBannerPictureForTest(_png);
    File(path!).deleteSync();
    await showDmBannerForTest(
      sender: 'master1',
      title: 'Ann',
      body: 'hi',
      prepared: (path: path),
    );
    expect(attempts, hasLength(1));
    expect(attachmentsOf(attempts.single), isEmpty);
  });

  test('the launch sweep takes old leftovers and makes no folder', () async {
    await sweepBannerPicturesAtLaunch();
    expect(pictures.existsSync(), isFalse);
    pictures.createSync(recursive: true);
    final old = File('${pictures.path}/old.png')..writeAsBytesSync(_png);
    old.setLastModifiedSync(
      DateTime.now().subtract(kBannerPictureLeftoverAge * 2),
    );
    final fresh = File('${pictures.path}/fresh.png')..writeAsBytesSync(_png);
    await sweepBannerPicturesAtLaunch();
    expect(old.existsSync(), isFalse);
    expect(fresh.existsSync(), isTrue);
  });
}
