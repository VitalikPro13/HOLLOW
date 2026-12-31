/// A file a storage node carried can be gigabytes, so nothing reads a stored
/// file whole over its limit (merge review of the storage epic, finding 1): the
/// poster cut ran with no tap each time the chat opened, and read our own 2 GB
/// video into memory to pipe it to ffmpeg.
library;

import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/audio_probe_service.dart';
import 'package:hollow/src/core/services/audio_transcode_service.dart';
import 'package:hollow/src/core/services/video_thumbnail_service.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late Directory root;
  late List<String> reads;
  late List<List<String>> ffmpegRuns;

  setUp(() {
    root = Directory.systemTemp.createTempSync('hollow_whole_read');
    overrideHollowDataDir(root.path);
    reads = [];
    ffmpegRuns = [];
    AtRest.debugRead = (path) async {
      reads.add(path);
      return Uint8List(24);
    };
    VideoThumbnailService.debugFfmpegPath = 'ffmpeg';
    VideoThumbnailService.debugStartProcess = (exe, args) async {
      ffmpegRuns.add(args);
      throw const ProcessException('ffmpeg', <String>[], 'stubbed in tests');
    };
    AudioTranscodeService.debugIsWindows = true;
  });

  tearDown(() {
    AtRest.debugRead = null;
    VideoThumbnailService.debugFfmpegPath = null;
    VideoThumbnailService.debugStartProcess = null;
    AudioTranscodeService.debugIsWindows = null;
    AudioProbeService.debugResetCache();
    try {
      root.deleteSync(recursive: true);
    } catch (_) {}
  });

  /// A stored file of [size] bytes on disk; sparse, so it costs no disk.
  String stored(String name, int size) {
    final files = Directory('${root.path}/files')..createSync(recursive: true);
    final path = '${files.path}/$name';
    File(path).openSync(mode: FileMode.write)
      ..truncateSync(size)
      ..closeSync();
    return path;
  }

  const over = kMaxFileSendBytes + AtRest.sealSlack + 1;

  group('AtRest.read', () {
    test('takes a file at the send limit, sealed, and none past it', () async {
      final at = stored('at.bin', over - 1);
      expect(await AtRest.read(at), hasLength(24));
      reads.clear();
      await expectLater(
          AtRest.read(stored('over.bin', over)), throwsA(isA<FileTooLargeToRead>()));
      expect(reads, isEmpty, reason: 'refused only after the read');
    });

    // The largest thing we send is a file at the limit, as a shard with its
    // header, stored sealed: 32 bytes and a tag a MiB (at_rest.rs).
    test('its slack covers a sealed transfer temp at the limit', () {
      const content = kMaxFileSendBytes + 16 + 4096;
      const sealed = content + 32 + 16 * (content ~/ (1024 * 1024) + 1);
      expect(sealed, lessThanOrEqualTo(over - 1));
    });

    test('takes its caller\'s own limit, and any size only when told so',
        () async {
      final path = stored('ring.mp3', over);
      expect(await AtRest.read(path, maxBytes: 50 * 1024 * 1024), hasLength(24));
      expect(await AtRest.read(path, maxBytes: null), hasLength(24));
      await expectLater(AtRest.read(path, maxBytes: 1024),
          throwsA(isA<FileTooLargeToRead>()));
    });

    test('leaves a missing file to the read', () async {
      expect(await AtRest.read('${root.path}/files/gone'), hasLength(24));
    });
  });

  group('ffmpeg never gets a node-size file', () {
    test('a poster', () async {
      final path = stored('own.mp4', over);
      expect(await VideoThumbnailService.ensureCachedThumb(path), isNull);
      expect(reads, isEmpty);
      expect(ffmpegRuns, isEmpty);
    });

    test('a length', () async {
      final path = stored('mix.flac', over);
      expect(await AudioProbeService.probeDurationMs(path), isNull);
      expect(await AudioProbeService.oggDurationMs(path), isNull);
      expect(reads, isEmpty);
      expect(ffmpegRuns, isEmpty);
      // A small one still goes to it.
      await AudioProbeService.probeDurationMs(stored('a.flac', 100));
      expect(ffmpegRuns, hasLength(1));
    });

    test('a transcode, which says it cannot play rather than throw', () async {
      final path = stored('book.ogg', over);
      expect(await AudioTranscodeService.ensurePlayable(path), isNull);
      expect(reads, isEmpty);
      expect(ffmpegRuns, isEmpty);
    });
  });

  group('a poster that failed', () {
    test('is not cut again each time the chat opens', () async {
      final path = stored('odd.mp4', 1000);
      // Two panes at once share the try; the next open does not repeat it.
      expect(
          await Future.wait([
            VideoThumbnailService.ensureCachedThumb(path),
            VideoThumbnailService.ensureCachedThumb(path),
          ]),
          [null, null]);
      expect(await VideoThumbnailService.ensureCachedThumb(path), isNull);
      expect(reads, hasLength(1));
      expect(ffmpegRuns, hasLength(1));
      // Another video, or the same name with other bytes, gets its own try.
      await VideoThumbnailService.ensureCachedThumb(stored('b.mp4', 1000));
      await VideoThumbnailService.ensureCachedThumb(stored('odd.mp4', 1001));
      expect(reads, hasLength(3));
    });
  });

  test('a poster that failed is tried again on the same video downloaded anew',
      () async {
    final path = stored('again.mp4', 1000);
    expect(await VideoThumbnailService.ensureCachedThumb(path), isNull);
    expect(reads, hasLength(1));
    File(path).deleteSync();
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(stored('again.mp4', 1000), path);
    expect(await VideoThumbnailService.ensureCachedThumb(path), isNull);
    expect(reads, hasLength(2));
  });

  test('a cached poster cleared from disk is cut again', () async {
    const channel = MethodChannel(VideoThumbnailService.nativeChannelName);
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(
        channel, (call) async => {'image': Uint8List(8)});
    VideoThumbnailService.debugNativeFrames = true;
    AtRest.debugWrite = (path, bytes) => File(path).writeAsBytes(bytes);
    final picks = Directory.systemTemp.createTempSync('hollow_pick');
    addTearDown(() {
      messenger.setMockMethodCallHandler(channel, null);
      VideoThumbnailService.debugNativeFrames = null;
      AtRest.debugWrite = null;
      picks.deleteSync(recursive: true);
    });
    final video = File('${picks.path}/a.mp4')..writeAsBytesSync([1]);
    final poster = await VideoThumbnailService.ensureCachedThumb(video.path);
    File(poster!).deleteSync();
    expect(await VideoThumbnailService.ensureCachedThumb(video.path), poster);
    expect(File(poster).existsSync(), isTrue);
  });

  group('AtRest.keep', () {
    late List<(String, bool)> holds;
    setUp(() {
      holds = [];
      AtRest.debugHold = (path, held) => holds.add((path, held));
    });
    tearDown(() => AtRest.debugHold = null);

    test('lets go with the last holder, once', () {
      final viewer = AtRest.keep('/f');
      final save = AtRest.keep('/f');
      final other = AtRest.keep('/g');
      expect(holds, [('/f', true), ('/g', true)]);
      save();
      save();
      expect(holds, hasLength(2), reason: 'a Save let go of the viewer\'s file');
      viewer();
      expect(holds.last, ('/f', false));
      other();
      expect(holds, hasLength(4));
      AtRest.keep('/f')();
      expect(holds.sublist(4), [('/f', true), ('/f', false)]);
    });

    test('refreshes before the hold lapses, until released', () async {
      final timers = <(Duration, void Function())>[];
      var cancelled = 0;
      await runZoned(
        () async {
          final done = AtRest.keep('/f');
          // Rust drops a hold three minutes after its last refresh.
          expect(timers.single.$1, lessThan(const Duration(minutes: 3)));
          timers.single.$2();
          expect(holds, [('/f', true), ('/f', true)]);
          done();
          expect(cancelled, 1);
        },
        zoneSpecification: ZoneSpecification(
          createPeriodicTimer: (self, parent, zone, period, f) {
            late final Timer t;
            t = _FakeTimer(() => cancelled++);
            timers.add((period, () => f(t)));
            return t;
          },
        ),
      );
    });
  });

  // Each reader below was judged by hand; a new one has to be too.
  test('the readers of a whole stored file are the judged ones', () {
    final whole = RegExp(r'\bAtRest\.read\(');
    final found = <String, int>{};
    final anySize = <String>[];
    for (final f in Directory('lib/src').listSync(recursive: true)) {
      if (f is! File || !f.path.endsWith('.dart')) continue;
      final path = f.path.replaceAll('\\', '/');
      if (path.startsWith('lib/src/rust/')) continue;
      final src = f.readAsStringSync();
      final n = whole.allMatches(src).length;
      if (n > 0) found[path] = n;
      if (src.contains('maxBytes: null')) anySize.add(path);
      if (!path.endsWith('/at_rest.dart')) {
        expect(src, isNot(contains('readAtRest(')), reason: path);
      }
    }
    expect(found, {
      'lib/src/core/providers/background_provider.dart': 1,
      'lib/src/core/services/attachment_export.dart': 1,
      'lib/src/core/services/audio_probe_service.dart': 2,
      'lib/src/core/services/audio_transcode_service.dart': 1,
      // At most the send limit: a larger file that was not sent is never copied.
      'lib/src/core/services/unsent_copies.dart': 1,
      'lib/src/core/services/video_thumbnail_service.dart': 1,
      'lib/src/core/services/webrtc_service.dart': 1,
      'lib/src/ui/call/call_ringtone.dart': 1,
      'lib/src/ui/chat/audio_message_bubble.dart': 1,
      'lib/src/ui/chat/chat_input_shortcuts.dart': 1,
    });
    String src(String path) => File(path).readAsStringSync();
    expect(src('lib/src/ui/call/call_ringtone.dart'),
        contains('maxBytes: PickedCopies.ringtoneMaxBytes'));
    // Asked before the read too: two callers of Copy image catch nothing.
    expect('maxBytes: kMaxShownImageBytes'.allMatches(
            src('lib/src/ui/chat/chat_input_shortcuts.dart')), hasLength(2));
    // The background this app wrote from memory.
    expect(anySize, ['lib/src/core/providers/background_provider.dart']);
  });

  test('the shown-image limit is the image gate\'s', () {
    final gate = File('rust/hollow_core/src/node/image_check.rs')
        .readAsStringSync()
        .split('const PEER: Budget')
        .last;
    final mib = RegExp(r'max_bytes: (\d+) \* 1024 \* 1024').firstMatch(gate)!;
    expect(kMaxShownImageBytes, int.parse(mib.group(1)!) * 1024 * 1024);
  });
}

class _FakeTimer implements Timer {
  _FakeTimer(this._onCancel);
  final void Function() _onCancel;
  @override
  void cancel() => _onCancel();
  @override
  bool get isActive => true;
  @override
  int get tick => 0;
}
