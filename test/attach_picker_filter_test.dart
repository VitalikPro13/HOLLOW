import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/moderation_format.dart';
import 'package:hollow/src/ui/chat/staged_attachments.dart';

/// The phone composer's "Photo or video" row once asked for pictures only, so
/// a library filtered to videos had none to offer.
void main() {
  for (final mediaOnly in [false, true]) {
    final where = mediaOnly ? 'a media-only channel' : 'any chat';

    test('iOS and a narrow desktop offer pictures and videos in $where', () {
      for (final platform in [TargetPlatform.iOS, TargetPlatform.macOS, TargetPlatform.windows]) {
      final pick = phonePickFilter(
        platform,
        photosAndVideos: true,
        mediaOnly: mediaOnly,
      );
      expect(pick!.type, FileType.media);
      expect(pick.extensions, isNull, reason: 'the plugin refuses a list here');
      }
    });

    test('Android takes the system photo picker in $where', () {
      expect(
        phonePickFilter(
          TargetPlatform.android,
          photosAndVideos: true,
          mediaOnly: mediaOnly,
        ),
        isNull,
        reason: 'the plugin offers only the documents browser or pictures',
      );
    });
  }

  test('Android photo picker picks stage as picker copies, an oversize one '
      'only to be refused, a failed one named', () async {
    TestWidgetsFlutterBinding.ensureInitialized();
    final calls = <MethodCall>[];
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('hollow/media_pick'),
            (call) async {
      calls.add(call);
      return [
        {'path': '/cache/file_picker/1/a.jpg', 'name': 'a.jpg', 'size': 3},
        {'path': null, 'name': 'long.mp4', 'size': 900000000},
        {'path': null, 'name': 'unknown.mp4', 'size': null},
        {'path': null, 'name': 'cloud.mov', 'failed': true},
      ];
    });
    final picked = (await pickPhotosAndVideos(maxItems: 3))!;
    expect(calls.single.arguments,
        {'maxBytes': kMaxFileSendBytes, 'maxItems': 3});
    expect(picked.picks.first.picked, isTrue);
    expect(picked.picks.first.path, '/cache/file_picker/1/a.jpg');
    expect(picked.picks, hasLength(3), reason: 'a failed pick stages nothing');
    for (final big in picked.picks.skip(1)) {
      expect(big.picked, isFalse, reason: 'nothing on disk to forget');
      expect(fileTooLargeToSend(big.sizeBytes), isTrue,
          reason: 'the admit step refuses it by size');
    }
    expect(picked.failed, ['cloud.mov']);
    expect(pickFailedNotice(1), isNot(contains('\u2014')));
  });

  // Review R2-4: the 34 MB cap trusted the provider's SIZE.
  test('Android\'s photo picker counts what it copies against the cap', () {
    final pick = File(
            'android/app/src/main/kotlin/com/anonlisten/hollow/MediaPick.kt')
        .readAsStringSync();
    expect(pick, contains('copyAtMost(from, to, maxBytes)'));
    expect(pick, contains('if (copied > maxBytes)'));
    expect(pick, contains('"failed" to true'));
    expect(pick, isNot(contains('mapNotNull { copy(')),
        reason: 'a failed copy is reported, never dropped');
    expect(pick, contains('putExtra(MediaStore.EXTRA_PICK_IMAGES_MAX, maxItems)'));
  });

  test('File takes anything, or a media-only channel\'s formats', () {
    for (final platform in [TargetPlatform.iOS, TargetPlatform.android]) {
      final any = phonePickFilter(
        platform,
        photosAndVideos: false,
        mediaOnly: false,
      )!;
      expect(any.type, FileType.any);
      expect(any.extensions, isNull);
      final media = phonePickFilter(
        platform,
        photosAndVideos: false,
        mediaOnly: true,
      )!;
      expect(media.type, FileType.custom);
      expect(media.extensions!.toSet(), kMediaOnlyExtensions);
    }
  });

  test('the phone composer picks through phonePickFilter', () {
    final src = File(
      'lib/src/ui/mobile/mobile_chat_route.dart',
    ).readAsStringSync();
    expect(src, contains('phonePickFilter('));
    expect(src, isNot(contains('FileType.image')));
  });

  test('Android\'s photo picker copies into the folder the sweep empties', () {
    final pick = File(
            'android/app/src/main/kotlin/com/anonlisten/hollow/MediaPick.kt')
        .readAsStringSync();
    expect(pick, contains('Intent(MediaStore.ACTION_PICK_IMAGES)'));
    expect(pick, isNot(contains('PickVisualMediaRequest')));
    expect(pick, contains('arrayOf("image/*", "video/*")'));
    expect(pick, contains('File(activity.cacheDir, "file_picker/'));
    final main = File(
            'android/app/src/main/kotlin/com/anonlisten/hollow/MainActivity.kt')
        .readAsStringSync();
    expect(main, contains('mediaPick.register('));
  });
}
