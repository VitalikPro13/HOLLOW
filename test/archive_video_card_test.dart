/// An imported archive's video (Vitalik, Dec 19: the viewer showed the
/// pictures and not the videos). An archive carries no poster, and a phone
/// never cuts one from a sealed file, so the card must still say which video
/// it is; its poster, where a computer cuts one, goes with the viewer's folder.
library;

import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/video_thumbnail_service.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/video_message_bubble.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:path/path.dart' as p;
import 'package:visibility_detector/visibility_detector.dart';

const _view = 'archive_view_0123456789abcdef0123456789abcdef';

void main() {
  late Directory root;
  late List<List<String>> ffmpegRuns;
  late List<String> wholeReads;

  setUp(() {
    VisibilityDetectorController.instance.updateInterval = Duration.zero;
    root = Directory.systemTemp.createTempSync('hollow_archive_video');
    overrideHollowDataDir(root.path);
    ffmpegRuns = <List<String>>[];
    wholeReads = <String>[];
    VideoThumbnailService.debugFfmpegPath = 'ffmpeg';
    VideoThumbnailService.debugNativeFrames = false;
    VideoThumbnailService.debugStartProcess = (exe, args) async {
      ffmpegRuns.add(args);
      throw const ProcessException('ffmpeg', <String>[], 'stubbed in tests');
    };
    AtRest.debugRead = (path) async {
      wholeReads.add(path);
      return Uint8List(0);
    };
  });

  tearDown(() {
    VideoThumbnailService.debugFfmpegPath = null;
    VideoThumbnailService.debugStartProcess = null;
    VideoThumbnailService.debugNativeFrames = null;
    AtRest.debugRead = null;
    try {
      root.deleteSync(recursive: true);
    } catch (_) {}
  });

  /// Where the archive viewer seals an attachment: `temp/archive_view_<hex>/`.
  String archivedVideo() {
    final dir = Directory(p.join(root.path, 'temp', _view))
      ..createSync(recursive: true);
    final path = p.join(dir.path, 'cd34.mp4');
    File(path).writeAsBytesSync(<int>[0x48, 0x46, 0x45, 0x31]);
    return path;
  }

  /// What `convertArchiveDmMessages` builds for an included video.
  FileAttachment archived(String path, {String? thumbB64}) => FileAttachment(
        fileId: 'cd34',
        fileName: 'Beach day.mp4',
        fileExt: 'mp4',
        mimeType: 'video/mp4',
        sizeBytes: 66897,
        isImage: false,
        totalChunks: 1,
        chunksReceived: 1,
        isComplete: true,
        diskPath: path,
        thumbB64: thumbB64,
      );

  Future<void> pumpBubble(WidgetTester tester, FileAttachment att,
      {Size? tileSize, bool isMine = false}) async {
    tester.view.physicalSize = const Size(800, 600);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });
    await tester.pumpWidget(
      ProviderScope(
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: Scaffold(
            body: Center(
              child: VideoMessageBubble(
                  attachment: att, tileSize: tileSize, isMine: isMine),
            ),
          ),
        ),
      ),
    );
    await tester.pump();
    await tester.pump();
  }

  Future<void> drain(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
  }

  testWidgets('an_archived_video_with_no_poster_names_itself', (tester) async {
    await pumpBubble(tester, archived(archivedVideo()));

    expect(find.byIcon(LucideIcons.play), findsOneWidget,
        reason: 'the archived video is here, so the card offers play');
    expect(find.text('Beach day.mp4'), findsOneWidget,
        reason: 'a card with no poster must say which video it is');
    expect(find.text('65.3 KB'), findsOneWidget);

    await drain(tester);
  });

  testWidgets('a_video_with_a_poster_shows_no_name', (tester) async {
    await pumpBubble(tester, archived(archivedVideo(), thumbB64: 'AAAA'));

    expect(find.text('Beach day.mp4'), findsNothing,
        reason: 'the poster already shows which video it is');

    await drain(tester);
  });

  testWidgets('an_album_tile_shows_no_name', (tester) async {
    await pumpBubble(tester, archived(archivedVideo()),
        tileSize: const Size(120, 120));

    expect(find.text('Beach day.mp4'), findsNothing,
        reason: 'a tile is too small for a name');

    await drain(tester);
  });

  // Review y1-archvideo P2 #2: "mine" in an archive is the archive's own
  // claim, and its bytes are whoever exported it.
  testWidgets('an_archived_video_claimed_as_mine_waits_for_a_tap',
      (tester) async {
    await pumpBubble(tester, archived(archivedVideo()), isMine: true);
    await tester.pump(const Duration(seconds: 1));

    expect(ffmpegRuns, isEmpty,
        reason: 'an archived video must not reach a decoder before a tap');
    expect(wholeReads, isEmpty,
        reason: 'nor be read whole for one before a tap');

    await tester.tap(find.byIcon(LucideIcons.play));
    await tester.pump();
    await tester.pump();
    expect(ffmpegRuns, hasLength(1),
        reason: 'the tap opens it, so a poster may be cut from here');

    await drain(tester);
  });

  test('an_archived_video_poster_stays_in_its_view_folder', () {
    final video = archivedVideo();
    final cache = VideoThumbnailService.thumbCachePathFor(video);
    expect(cache, isNotNull);
    expect(p.dirname(cache!), p.dirname(video),
        reason: 'files/ would keep the poster after the viewer closes');

    Directory(p.dirname(video)).deleteSync(recursive: true);
    expect(VideoThumbnailService.thumbCachePathFor(video), isNull,
        reason: 'a closed view takes no poster');
  });

  test('a_look_alike_folder_keeps_its_poster_in_files', () {
    for (final folder in [
      p.join(root.path, 'temp', 'archive_view_0123'),
      p.join(root.path, 'temp', 'archive_view_0123456789ABCDEF0123456789ABCDEF'),
      p.join(root.path, 'files', _view),
      p.join(root.path, 'temp', _view, 'sub'),
    ]) {
      Directory(folder).createSync(recursive: true);
      final video = p.join(folder, 'x.mp4');
      File(video).writeAsBytesSync(<int>[1]);
      final cache = VideoThumbnailService.thumbCachePathFor(video);
      expect(p.dirname(cache!), p.join(root.path, 'files'), reason: folder);
    }
  });
}
