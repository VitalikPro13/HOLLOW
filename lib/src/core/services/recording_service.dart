import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:path/path.dart' as p;

import '../../rust/api/network.dart' as network_api;
import '../../rust/api/wipe.dart' as wipe_api;
import '../perf_sentinel.dart';
import 'macos_version.dart';
import 'screen_audio_renderer.dart';
import 'video_thumbnail_service.dart';

void _recLog(String msg) {
  network_api.logFromDart(message: '[REC] $msg');
}

/// Outcome of a recording session.
class RecordingResult {
  final String filePath;
  final Duration duration;
  final bool capturedSystemAudio;

  const RecordingResult({
    required this.filePath,
    required this.duration,
    required this.capturedSystemAudio,
  });
}

/// Records a call into an MP4 the user can upload: the picture of what we
/// share (or Hollow's own window), the whole call's audio and the microphone.
///
/// One recording at a time; the MP4 is the only artifact left behind.
class RecordingService {
  @visibleForTesting
  RecordingService.internal();

  static final RecordingService _instance = RecordingService.internal();

  /// Test seam: stands in for the platform recorder.
  @visibleForTesting
  static RecordingService? debugOverride;

  static RecordingService get instance => debugOverride ?? _instance;

  static const MethodChannel _channel = MethodChannel('FlutterWebRTC.Method');

  Process? _process;
  bool _nativeRecording = false; // true when macOS native path is active
  String? _currentFilePath;
  DateTime? _startedAt;
  bool _capturedSystemAudio = false;
  // macOS answers whether it takes watched shares' sound from their packets
  // (26 and later); earlier its system tap hears the playback helper.
  bool _sharesInProcess = false;
  Completer<int>? _exitCompleter;
  final StringBuffer _stderrTail = StringBuffer();
  static const int _stderrTailLimit = 4096;

  bool get isRecording => _process != null || _nativeRecording;
  String? get currentFilePath => _currentFilePath;
  DateTime? get startedAt => _startedAt;

  /// Where recordings are saved, whether or not the folder exists yet. Every
  /// profile on the computer shares it.
  static String get recordingsFolderPath {
    final home = Platform.environment['HOME'] ??
        Platform.environment['USERPROFILE'] ??
        Directory.systemTemp.path;
    return Platform.isMacOS
        ? p.join(home, 'Movies', 'Hollow Recordings')
        : p.join(home, 'Videos', 'Hollow Recordings');
  }

  /// Returns the directory where recordings are saved. Created if missing.
  Future<Directory> get recordingsDir async {
    final dir = Directory(recordingsFolderPath);
    if (!dir.existsSync()) {
      dir.createSync(recursive: true);
    }
    return dir;
  }

  String _timestampedFileName() {
    final n = DateTime.now();
    String two(int v) => v.toString().padLeft(2, '0');
    return 'Hollow_${n.year}-${two(n.month)}-${two(n.day)}_${two(n.hour)}-${two(n.minute)}-${two(n.second)}.mp4';
  }

  /// Begins recording. Throws [StateError] when already recording, or
  /// [RecordingException] on backend failure, native or ffmpeg.
  ///
  /// [renderDeviceId] / [captureDeviceId] (Windows only) are the MMDevice
  /// endpoint ids Hollow is configured to use, so the recorder loopbacks the
  /// device remote voices actually play on and captures the mic actually in
  /// use, not the eConsole defaults (#53).
  ///
  /// [videoTrackId] names our share's video track: the picture is exactly
  /// what we share. Without it the picture is Hollow's own window, never the
  /// whole screen (#171).
  Future<void> start({
    String? renderDeviceId,
    String? captureDeviceId,
    String? videoTrackId,
  }) async {
    if (isRecording) {
      throw StateError('Already recording');
    }

    final dir = await recordingsDir;
    final outFile = p.join(dir.path, _timestampedFileName());
    // Listed before the recorder starts, so wiping this profile takes even a
    // recording a crash cut short, and never another profile's.
    await wipe_api.rememberRecording(path: outFile);

    // macOS: ScreenCaptureKit + AVAssetWriter, Windows: Graphics Capture + MF.
    // Both produce MP4 (H.264 + AAC) with mic and system audio natively.
    if (Platform.isMacOS || Platform.isWindows) {
      final method = Platform.isMacOS
          ? 'hollowMacStartScreenRecord'
          : 'hollowWinStartScreenRecord';
      try {
        final res =
            await PerfSentinel.timedChannelCall<Map<Object?, Object?>>(
          _channel,
          method,
          {
            'path': outFile,
            'videoTrackId': ?videoTrackId,
            if (Platform.isWindows && renderDeviceId != null &&
                renderDeviceId.isNotEmpty)
              'renderDeviceId': renderDeviceId,
            if (Platform.isWindows && captureDeviceId != null &&
                captureDeviceId.isNotEmpty)
              'captureDeviceId': captureDeviceId,
          },
        );
        _capturedSystemAudio = res?['capturedSystemAudio'] == true;
        _sharesInProcess = res?['sharesInProcess'] == true;
      } on PlatformException catch (e) {
        throw RecordingException('Recording start failed: ${e.message ?? e.code}');
      }
      _nativeRecording = true;
      _currentFilePath = outFile;
      _startedAt = DateTime.now();
      return;
    }

    // Linux fallback: ffmpeg.
    final ffmpeg = VideoThumbnailService.findFfmpegBinary();
    if (ffmpeg == null) {
      throw const RecordingException(
        'ffmpeg binary not found. Install it or bundle it next to the app',
      );
    }

    final args = _linuxArgs(outFile);

    debugPrint('[REC] spawn $ffmpeg ${args.join(" ")}');

    final process = await Process.start(ffmpeg, args, runInShell: false);
    _process = process;
    _currentFilePath = outFile;
    _startedAt = DateTime.now();
    _exitCompleter = Completer<int>();
    _stderrTail.clear();

    // Mirror stderr to a sidecar log file next to the (planned) output AND
    // buffer the tail in-memory so we can include it in the failure message.
    final stderrLog = File('$outFile.stderr.log').openWrite();
    process.stderr.transform(utf8.decoder).listen((chunk) {
      stderrLog.write(chunk);
      debugPrint('[REC ffmpeg] ${chunk.trimRight()}');
      _stderrTail.write(chunk);
      if (_stderrTail.length > _stderrTailLimit) {
        final s = _stderrTail.toString();
        _stderrTail.clear();
        _stderrTail.write(s.substring(s.length - _stderrTailLimit));
      }
    }, onError: (e) {
      debugPrint('[REC] stderr stream error: $e');
    }, onDone: () {
      stderrLog.close();
    });
    process.stdout.listen((_) {}, onError: (_) {});
    unawaited(process.exitCode.then((code) {
      _exitCompleter?.complete(code);
    }));
  }

  /// Hands a received share packet (`[seq:4 LE][opus]`, as the share-audio
  /// receiver gets it) to a running macOS recording, at the [gain] we hear
  /// that share with. macOS 26 leaves Hollow and its playback helper out of
  /// every system tap, so the recorder decodes the share's sound itself;
  /// earlier macOS and Windows hear the helper play it and need nothing here.
  void sharePacket(String key, Uint8List packet, double gain) {
    if (!debugIsMacOS || !_nativeRecording || !_sharesInProcess) return;
    if (!ScreenAudioRenderer.isPlayable(packet)) return;
    _channel.invokeMethod<void>('hollowMacRecordSharePacket', {
      'key': key,
      'packet': Uint8List.sublistView(packet, 4),
      'gain': gain.clamp(0.0, 1.0).toDouble(),
    }).catchError((_) {});
  }

  /// The receiver named [key] stopped: a macOS recording drops its decoder.
  void shareEnded(String key) {
    if (!debugIsMacOS || !_nativeRecording || !_sharesInProcess) return;
    _channel.invokeMethod<void>('hollowMacRecordShareEnded', {'key': key})
        .catchError((_) {});
  }

  /// Test seams: the platform and a running native recording.
  @visibleForTesting
  static bool debugIsMacOS = Platform.isMacOS;
  @visibleForTesting
  set debugNativeRecording(bool on) => _nativeRecording = on;
  @visibleForTesting
  set debugSharesInProcess(bool on) => _sharesInProcess = on;

  /// Points the picture at our share's new video track, after the share
  /// changed source (#172). The file, its audio and its clock carry on.
  Future<void> followTrack(String videoTrackId) async {
    if (!_nativeRecording) return;
    final method = Platform.isMacOS
        ? 'hollowMacRecordFollowTrack'
        : 'hollowWinRecordFollowTrack';
    try {
      await PerfSentinel.timedChannelCall<bool>(
          _channel, method, {'videoTrackId': videoTrackId});
    } on PlatformException catch (e) {
      _recLog('follow track failed: ${e.code} ${e.message}');
    }
  }

  /// Asks the native recorder to finalize. Windows answers `true`, macOS a
  /// map whose `diag` carries the writer's counts (how much of the call's
  /// sound and the mic reached the file); returned for the log.
  @visibleForTesting
  static Future<String?> nativeStop(String method) async {
    final res = await PerfSentinel.timedChannelCall<Object?>(_channel, method);
    if (res is Map) {
      final diag = res['diag'];
      if (diag is String && diag.isNotEmpty) return diag;
    }
    return null;
  }

  /// Stop the current recording, finalize the MP4, and return the result.
  /// Returns null if no recording was active.
  Future<RecordingResult?> stop() async {
    final filePath = _currentFilePath;
    final startedAt = _startedAt;
    final capturedSystem = _capturedSystemAudio;
    if (filePath == null || startedAt == null) return null;

    // Native path (macOS/Windows): ask the native recorder to flush & finalize.
    if (_nativeRecording) {
      final method = Platform.isMacOS
          ? 'hollowMacStopScreenRecord'
          : 'hollowWinStopScreenRecord';
      try {
        final diag = await nativeStop(method);
        _recLog('native stop OK ($method)${diag == null ? '' : ' $diag'}');
      } on PlatformException catch (e) {
        // The native recorder embeds writer status, per-track sample counts
        // and the AVAssetWriter error in the message.
        _recLog('native stop FAILED: ${e.code} ${e.message}');
      }
      final duration = DateTime.now().difference(startedAt);
      _nativeRecording = false;
      _currentFilePath = null;
      _startedAt = null;
      _capturedSystemAudio = false;
      _sharesInProcess = false;

      final outFile = File(filePath);
      final outSize = outFile.existsSync() ? outFile.lengthSync() : 0;
      if (outSize < 1024) {
        if (outFile.existsSync()) {
          try { outFile.deleteSync(); } catch (_) {}
        }
        throw RecordingException('Recording failed (${outSize}B written)');
      }
      return RecordingResult(
        filePath: filePath,
        duration: duration,
        capturedSystemAudio: capturedSystem,
      );
    }

    final proc = _process;
    if (proc == null) return null;

    // Sending 'q' on stdin makes ffmpeg flush the moov atom; SIGINT or
    // SIGKILL would leave a corrupt MP4. Escalate through the signals only
    // if it will not budge, such as when it is stuck waiting for frames from
    // a broken capture pipeline.
    try {
      proc.stdin.write('q');
      await proc.stdin.flush();
      await proc.stdin.close();
    } catch (_) {}

    int? exitCode;
    Future<int?> waitFor(Duration d) async {
      try {
        return await _exitCompleter!.future.timeout(d);
      } on TimeoutException {
        return null;
      }
    }

    exitCode = await waitFor(const Duration(seconds: 2));
    if (exitCode == null && !Platform.isWindows) {
      proc.kill(ProcessSignal.sigint);
      exitCode = await waitFor(const Duration(seconds: 2));
    }
    if (exitCode == null) {
      proc.kill(ProcessSignal.sigterm);
      exitCode = await waitFor(const Duration(seconds: 1));
    }
    if (exitCode == null && !Platform.isWindows) {
      proc.kill(ProcessSignal.sigkill);
      exitCode = await waitFor(const Duration(seconds: 1));
    }

    if (Platform.isMacOS) {
      try {
        await PerfSentinel.timedChannelCall<bool>(
            _channel, 'hollowMacStopRecordingAudio');
      } catch (_) {}
    }

    final duration = DateTime.now().difference(startedAt);
    _process = null;
    _currentFilePath = null;
    _startedAt = null;
    _capturedSystemAudio = false;
    _exitCompleter = null;

    final outFile = File(filePath);
    final outSize = outFile.existsSync() ? outFile.lengthSync() : 0;
    if (outSize < 1024) {
      final tail = _stderrTail.toString().trim();
      final detail = tail.isEmpty ? '' : '\n${_lastLines(tail, 10)}';
      // Clean up zero-byte garbage.
      if (outFile.existsSync()) {
        try { outFile.deleteSync(); } catch (_) {}
      }
      throw RecordingException(
          'Recording failed (exit=$exitCode, ${outSize}B)$detail');
    }

    return RecordingResult(
      filePath: filePath,
      duration: duration,
      capturedSystemAudio: capturedSystem,
    );
  }

  List<String> _linuxArgs(String outFile) {
    return [
      '-y',
      '-hide_banner',
      '-loglevel', 'warning',
      '-f', 'x11grab',
      '-framerate', '30',
      '-i', ':0.0',
      '-f', 'pulse',
      '-i', 'default',
      '-c:v', 'libx264',
      '-preset', 'veryfast',
      '-pix_fmt', 'yuv420p',
      '-c:a', 'aac',
      '-b:a', '160k',
      '-movflags', '+faststart',
      outFile,
    ];
  }

  /// Whether recording is supported on this platform. macOS needs 13.0+,
  /// below which the native ScreenCaptureKit recorder errors out.
  static bool get isAvailable {
    if (Platform.isMacOS) return MacOsScreenAudioSupport.canRecord;
    if (Platform.isWindows) return true;
    return VideoThumbnailService.isAvailable;
  }

  static String _lastLines(String text, int n) {
    final lines = text.split('\n');
    if (lines.length <= n) return text;
    return lines.sublist(lines.length - n).join('\n');
  }
}

class RecordingException implements Exception {
  final String message;
  const RecordingException(this.message);

  @override
  String toString() => 'RecordingException: $message';
}
