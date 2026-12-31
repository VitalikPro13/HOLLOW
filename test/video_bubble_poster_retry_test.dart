/// A video whose poster could not be cut keeps its placeholder; once its bytes
/// are removed and land again with the chat open, the cut is tried again.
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
import 'package:visibility_detector/visibility_detector.dart';

void main() {
  late Directory root;
  late List<String> reads;

  setUp(() {
    VisibilityDetectorController.instance.updateInterval = Duration.zero;
    root = Directory.systemTemp.createTempSync('hollow_poster_retry');
    overrideHollowDataDir(root.path);
    reads = [];
    AtRest.debugRead = (path) async {
      reads.add(path);
      return Uint8List(24);
    };
    VideoThumbnailService.debugFfmpegPath = 'ffmpeg';
    VideoThumbnailService.debugStartProcess = (exe, args) async =>
        throw const ProcessException('ffmpeg', <String>[], 'stubbed in tests');
  });

  tearDown(() {
    AtRest.debugRead = null;
    VideoThumbnailService.debugFfmpegPath = null;
    VideoThumbnailService.debugStartProcess = null;
    try {
      root.deleteSync(recursive: true);
    } catch (_) {}
  });

  testWidgets('a poster that failed is tried again when the bytes land anew',
      (tester) async {
    final file = File('${root.path}/files/own.mp4')
      ..createSync(recursive: true);

    Future<void> show({required bool here}) async {
      await tester.pumpWidget(ProviderScope(
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: Scaffold(
            body: Center(
              child: VideoMessageBubble(
                attachment: FileAttachment(
                  fileId: 'own-video',
                  fileName: 'own.mp4',
                  fileExt: 'mp4',
                  mimeType: 'video/mp4',
                  sizeBytes: 1000,
                  isImage: false,
                  width: 320,
                  height: 180,
                  totalChunks: 1,
                  isComplete: here,
                  diskPath: here ? file.path : null,
                ),
                onDownload: () {},
                isMine: true,
              ),
            ),
          ),
        ),
      ));
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 50)));
      await tester.pump();
    }

    file.writeAsBytesSync(List.filled(1000, 1));
    await show(here: true);
    expect(reads, hasLength(1));
    await show(here: true);
    expect(reads, hasLength(1), reason: 'the same bytes are not tried twice');

    file.deleteSync();
    await show(here: false);
    file.writeAsBytesSync(List.filled(1000, 2));
    await show(here: true);
    expect(reads, hasLength(2), reason: 'new bytes, no new try');

    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
  });
}
