/// Play on a video a storage node is still filling (storage nodes, S6): the
/// bubble offers Play while the node fills it, a tap asks Rust for the
/// loopback stream of THIS file from THIS author, an answer of "not yet"
/// leaves the poster and Play in place, and once the bytes are here a tap
/// plays the file itself and asks for no stream.
library;

import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/video_playback_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/video_thumbnail_service.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/video_message_bubble.dart';
import 'package:hollow/src/ui/media/media_playback_session.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:video_player/video_player.dart';
import 'package:visibility_detector/visibility_detector.dart';

const _fid = 'vid-from-a-node';
const _author = 'author-master-id';

void main() {
  late Directory root;
  late List<(String, String)> asked;

  setUp(() {
    VisibilityDetectorController.instance.updateInterval = Duration.zero;
    root = Directory.systemTemp.createTempSync('hollow_node_stream');
    overrideHollowDataDir(root.path);
    asked = <(String, String)>[];
    AtRest.debugNodeStreamUrl = (fileId, peerId) async {
      asked.add((fileId, peerId));
      throw AtRest.nodeStreamNotYet;
    };
    VideoThumbnailService.debugFfmpegPath = 'ffmpeg';
    VideoThumbnailService.debugStartProcess = (exe, args) async =>
        throw const ProcessException('ffmpeg', <String>[], 'stubbed in tests');
  });

  tearDown(() {
    MediaPlaybackSession.debugOpen = null;
    AtRest.debugNodeStreamUrl = null;
    VideoThumbnailService.debugFfmpegPath = null;
    VideoThumbnailService.debugStartProcess = null;
    try {
      root.deleteSync(recursive: true);
    } catch (_) {}
  });

  const video = FileAttachment(
    fileId: _fid,
    fileName: 'clip.mp4',
    fileExt: 'mp4',
    mimeType: 'video/mp4',
    sizeBytes: 6 * 1024 * 1024,
    isImage: false,
    width: 320,
    height: 180,
    totalChunks: 6,
    chunksReceived: 0,
    isComplete: false,
  );

  Future<ProviderContainer> pumpBubble(WidgetTester tester, {Size? tileSize}) async {
    tester.view.physicalSize = const Size(800, 600);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });
    final container = ProviderContainer();
    addTearDown(container.dispose);
    await tester.pumpWidget(
      UncontrolledProviderScope(
        container: container,
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: Scaffold(
            body: Center(
              child: VideoMessageBubble(
                attachment: video,
                onDownload: () {},
                tileSize: tileSize,
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pump();
    return container;
  }

  Future<void> drain(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
  }

  for (final state in [FileAvailabilityState.node, FileAvailabilityState.ownNode]) {
    testWidgets('$state: Play asks for this file from its author', (tester) async {
      final c = await pumpBubble(tester);
      expect(find.byIcon(LucideIcons.play), findsNothing,
          reason: 'no bytes and no node fill: nothing to play yet');

      c.read(fileTransferProvider.notifier).onFileAvailability(_fid, state, _author);
      await tester.pump();
      expect(find.byIcon(LucideIcons.play), findsOneWidget,
          reason: 'a node fill in flight can be played');

      await tester.tap(find.byIcon(LucideIcons.play));
      await tester.pump();
      await tester.pump();
      expect(asked, [(_fid, _author)]);
      expect(find.byIcon(LucideIcons.play), findsOneWidget,
          reason: '"not yet" keeps the poster and Play');

      await drain(tester);
    });
  }

  // Rust sends the state once, when the fill starts, then only progress.
  for (final state in [FileAvailabilityState.node, FileAvailabilityState.ownNode]) {
    testWidgets('$state: Play stays while the chunks arrive', (tester) async {
      final c = await pumpBubble(tester);
      final notifier = c.read(fileTransferProvider.notifier);
      notifier.onFileAvailability(_fid, state, _author);
      for (final chunks in [0, 2, 4]) {
        notifier.onFileProgress(_fid, chunks, 6);
        await tester.pump();
        expect(find.byIcon(LucideIcons.play), findsOneWidget,
            reason: 'the node is still filling it after chunk $chunks');
      }

      await tester.tap(find.byIcon(LucideIcons.play));
      await tester.pump();
      await tester.pump();
      expect(asked, [(_fid, _author)]);

      await drain(tester);
    });
  }

  testWidgets('taps while Play prepares ask for one stream', (tester) async {
    final pending = Completer<String>();
    AtRest.debugNodeStreamUrl = (fileId, peerId) {
      asked.add((fileId, peerId));
      return pending.future;
    };
    final c = await pumpBubble(tester);
    c.read(fileTransferProvider.notifier)
        .onFileAvailability(_fid, FileAvailabilityState.node, _author);
    await tester.pump();

    final play = find.byIcon(LucideIcons.play);
    await tester.tap(play);
    await tester.tap(play, warnIfMissed: false);
    await tester.tap(play, warnIfMissed: false);
    await tester.pump();
    expect(asked, [(_fid, _author)],
        reason: 'one Play asks Rust once, however often it is tapped');

    pending.completeError(AtRest.nodeStreamNotYet);
    await tester.pump();
    await drain(tester);
  });

  // The first chunks can take a while, and so can a download that ends meanwhile.
  for (final (how, ends) in [
    ('stream', false),
    ('finished file', true),
  ]) {
    testWidgets('a $how that comes after another video started stays at its poster',
        (tester) async {
      final opened = <String, VideoPlayerController>{};
      MediaPlaybackSession.debugOpen = (path) async {
        final c =
            VideoPlayerController.networkUrl(Uri.parse('https://example.invalid'));
        opened[path] = c;
        return MediaPlaybackSession.debugWrap(c, path);
      };
      var pending = Completer<String>();
      AtRest.debugNodeStreamUrl = (_, _) => pending.future;
      final c = await pumpBubble(tester);
      final notifier = c.read(fileTransferProvider.notifier);
      notifier.onFileAvailability(_fid, FileAvailabilityState.node, _author);
      await tester.pump();
      final path = '${root.path}${Platform.pathSeparator}$_fid.mp4';

      Future<bool> comes({required bool wanted}) async {
        opened.clear();
        pending = Completer<String>();
        await tester.tap(find.byIcon(LucideIcons.play));
        await tester.pump();
        if (!wanted) {
          c.read(currentlyPlayingVideoProvider.notifier).state = 'another';
        }
        if (ends && !wanted) {
          File(path).writeAsBytesSync(<int>[0x48, 0x46, 0x45, 0x31]);
          notifier.onFileCompleted(_fid, path);
          pending.completeError(AtRest.nodeStreamComplete);
        } else if (!ends) {
          pending.complete('http://127.0.0.1:1/x');
        }
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 100));
        expect(opened, hasLength(1));
        return opened.values.single.value.isPlaying;
      }

      expect(await comes(wanted: false), isFalse);
      expect(find.byIcon(LucideIcons.play), findsOneWidget);
      // The finished file is here now, so this press asks for no stream.
      expect(await comes(wanted: true), isTrue, reason: 'nothing else plays now');

      await drain(tester);
    });
  }

  testWidgets('an album tile streams a video its node is filling', (tester) async {
    final c = await pumpBubble(tester, tileSize: const Size(160, 160));
    c.read(fileTransferProvider.notifier)
        .onFileAvailability(_fid, FileAvailabilityState.node, _author);
    await tester.pump();

    await tester.tap(find.byType(VideoMessageBubble));
    await tester.pump();
    await tester.pump();
    expect(asked, [(_fid, _author)],
        reason: 'the viewer gets the node stream, since there is no file to open');

    await drain(tester);
  });

  testWidgets('once the bytes are here, Play asks for no stream', (tester) async {
    final c = await pumpBubble(tester);
    final notifier = c.read(fileTransferProvider.notifier);
    notifier.onFileAvailability(_fid, FileAvailabilityState.node, _author);
    await tester.pump();
    final files = Directory('${root.path}${Platform.pathSeparator}files')
      ..createSync(recursive: true);
    final path = '${files.path}${Platform.pathSeparator}$_fid.mp4';
    File(path).writeAsBytesSync(<int>[0x48, 0x46, 0x45, 0x31]);
    notifier.onFileCompleted(_fid, path);
    await tester.pump();

    await tester.tap(find.byIcon(LucideIcons.play));
    await tester.pump();
    await tester.pump();
    expect(asked, isEmpty, reason: 'a finished file plays from disk');

    await drain(tester);
  });
}
