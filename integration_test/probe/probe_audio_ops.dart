import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart' as webrtc_helper;
import 'package:hollow/src/core/providers/call_provider.dart'
    show callProvider;
import 'package:hollow/src/core/providers/camera_preview_provider.dart';
import 'package:hollow/src/core/services/mic_level_capture.dart';
import 'package:hollow/src/core/services/webrtc_native_log.dart';
import 'package:hollow/src/core/providers/settings_provider.dart'
    show audioInputDeviceProvider, audioOutputDeviceProvider;
import 'package:win32audio/win32audio.dart' as win32audio;

/// Capture-path probe ops for desktop audio measurements (Windows capture
/// rate, echo and ducking rigs). Thrown messages become step failures.
class ProbeAudioOps {
  ProbeAudioOps(this.outDir);

  final String outDir;
  final Map<int, Process> _spawned = {};

  /// `{"op":"webrtc_log"}`: libwebrtc's own log lines into hollow_debug.log
  /// at HOLLOW_WEBRTC_LOG's level, as `main()` does (the probe skips it).
  String webrtcLog() {
    WebRtcNativeLog.start();
    return 'webrtc_log ${Platform.environment['HOLLOW_WEBRTC_LOG'] ?? 'warning'}';
  }

  /// `{"op":"capture_status"}`: the capture processor's reading as
  /// getCaptureLevel gives it: rate, bufferSize, the level and the voice
  /// chain's `voice` map (state, engine, fallback, frames, rc, delayMs).
  Future<String> captureStatus() async {
    final level = await webrtc_helper.Helper.getCaptureLevel();
    return 'capture_status ${jsonEncode(level)}';
  }

  /// `{"op":"capture_record","action":"start","name":"tap.wav"}` records the
  /// processed capture (what Opus encodes) into the peer's out folder;
  /// `"action":"stop"` finalizes it and reports its size.
  Future<String> captureRecord(Map<String, dynamic> step) async {
    final action = '${step['action'] ?? 'start'}';
    final name = '${step['name'] ?? 'capture_tap.wav'}';
    if (name.contains('/') || name.contains('\\') || name.contains('..')) {
      throw StateError('capture_record: name must be a bare file name');
    }
    final path = '$outDir${Platform.pathSeparator}$name';
    if (action == 'start') {
      final ok = await webrtc_helper.Helper.startCaptureRecord(path);
      if (!ok) throw StateError('capture_record: start refused for $path');
      return 'capture_record started $path';
    }
    await webrtc_helper.Helper.stopCaptureRecord();
    await Future<void>.delayed(const Duration(milliseconds: 500));
    final file = File(path);
    final size = file.existsSync() ? file.lengthSync() : -1;
    return 'capture_record stopped $path bytes=$size';
  }

  /// `{"op":"mic_take","path":"/abs/take.wav"}`: the Settings microphone test
  /// records this mono 48 kHz 16-bit take instead of the device, for a peer
  /// whose microphone is denied (macOS). No path = the device again.
  String micTake(Map<String, dynamic> step) {
    final path = step['path'] as String?;
    if (path == null) {
      micPcmBackendFactory = MicPcmBackend.forPlatform;
      return 'mic_take off';
    }
    final wav = File(path).readAsBytesSync();
    if (wav.length < 44 || ByteData.sublistView(wav).getUint32(24, Endian.little) != 48000) {
      throw StateError('mic_take: not a 48 kHz take: $path');
    }
    micPcmBackendFactory = () => _TakePcmBackend(Uint8List.sublistView(wav, 44));
    return 'mic_take $path';
  }

  /// `{"op":"audio_device","kind":"input|output","name":"CABLE Output"}`
  /// picks the first Windows endpoint whose name contains `name` through the
  /// same providers Settings writes; `"name":""` goes back to the default.
  Future<String> audioDevice(
      ProviderContainer c, Map<String, dynamic> step) async {
    if (!Platform.isWindows) return 'audio_device unsupported';
    final kind = '${step['kind']}';
    final want = '${step['name'] ?? ''}';
    final input = kind == 'input';
    if (!input && kind != 'output') {
      throw StateError('audio_device: kind must be input or output');
    }
    String? id;
    var label = 'default';
    if (want.isNotEmpty) {
      final devices = await win32audio.Audio.enumDevices(input
              ? win32audio.AudioDeviceType.input
              : win32audio.AudioDeviceType.output) ??
          const [];
      final hit = devices.where((d) => d.name.contains(want)).toList();
      if (hit.isEmpty) {
        throw StateError('audio_device: no $kind named like "$want" among '
            '${devices.map((d) => d.name).join(' | ')}');
      }
      id = hit.first.id;
      label = hit.first.name;
    }
    if (input) {
      await c.read(audioInputDeviceProvider.notifier).setDevice(id);
    } else {
      await c.read(audioOutputDeviceProvider.notifier).setDevice(id);
    }
    return 'audio_device $kind=$label';
  }

  /// `{"op":"call_volume","value":0.3}`: how loud this peer hears the DM
  /// call's far end (the slider's path).
  Future<String> callVolume(
      ProviderContainer c, Map<String, dynamic> step) async {
    final v = (step['value'] as num).toDouble();
    await c.read(callProvider.notifier).setRemoteVolume(v);
    return 'call_volume $v';
  }

  /// `{"op":"call_video","ms":3000,"grab":"name"}`: the DM call's pictures over
  /// `ms`: per direction the size and pictures a second, and the blur filter's own
  /// reading of our camera, the Settings check's included. `grab` writes the newest
  /// received picture to `<name>.png`: a shot of the app cannot show video.
  Future<String> callVideo(
      ProviderContainer c, Map<String, dynamic> step) async {
    final pc = c.read(callProvider.notifier).voiceService?.peerConnection;
    Future<Map<String, Map<dynamic, dynamic>>> read() async => {
          for (final r in await pc?.getStats() ?? const <webrtc_helper.StatsReport>[])
            if (r.values['kind'] == 'video' &&
                (r.type == 'inbound-rtp' || r.type == 'outbound-rtp'))
              r.id: {...r.values, 'way': r.type == 'inbound-rtp' ? 'in' : 'out'},
        };
    final ms = step['ms'] as int? ?? 2000;
    final before = await read();
    await Future<void>.delayed(Duration(milliseconds: ms));
    final out = <String, Object?>{};
    for (final MapEntry(key: id, value: v) in (await read()).entries) {
      final counter = v['way'] == 'in' ? 'framesDecoded' : 'framesEncoded';
      final now = (v[counter] as num?) ?? 0;
      final was = (before[id]?[counter] as num?) ?? 0;
      out['${v['way']}:${v['mid'] ?? id}'] = '${v['frameWidth']}x${v['frameHeight']} '
          'fps=${((now - was) * 1000 / ms).toStringAsFixed(1)} frames=$now '
          'keysLost=${v['pliCount']} codec=${v['codecId']}';
    }
    final cameras = {
      for (final s in await pc?.getSenders() ?? const <webrtc_helper.RTCRtpSender>[])
        if (s.track?.kind == 'video') 'call': s.track!.id!,
    };
    final checked = c
        .read(cameraPreviewProvider)
        .renderer
        ?.srcObject
        ?.getVideoTracks()
        .firstOrNull;
    if (checked != null) cameras['check'] = checked.id!;
    for (final MapEntry(:key, :value) in cameras.entries) {
      try {
        out['blur:$key'] = await webrtc_helper.Helper.cameraBlurStats(value);
      } catch (e) {
        out['blur:$key'] = '$e';
      }
    }
    final grab = step['grab'] as String?;
    if (grab != null) {
      final got = [
        for (final r in await pc?.getReceivers() ?? const <webrtc_helper.RTCRtpReceiver>[])
          if (r.track?.kind == 'video') r.track!,
      ];
      for (final (i, track) in got.indexed) {
        try {
          final png = await track.captureFrame();
          final name = i == 0 ? grab : '$grab-$i';
          File('$outDir${Platform.pathSeparator}$name.png')
              .writeAsBytesSync(png.asUint8List());
          out['grab:$name'] = png.lengthInBytes;
        } catch (e) {
          out['grab:$i'] = '$e';
        }
      }
    }
    return 'call_video ${jsonEncode(out)}';
  }

  /// `{"op":"spawn","exe":"...","args":[...],"wait":true,"timeout_ms":60000}`
  /// starts a measuring helper in the peer's own desktop session (a player
  /// or a listener); with `wait` it returns its exit code and output tail,
  /// else its pid for a later `{"op":"spawn_stop","pid":N}`.
  Future<String> spawn(Map<String, dynamic> step) async {
    final exe = '${step['exe']}';
    final args = [for (final a in (step['args'] as List? ?? const [])) '$a'];
    final process = await Process.start(exe, args, workingDirectory: outDir);
    final out = StringBuffer();
    process.stdout.transform(utf8.decoder).listen(out.write);
    process.stderr.transform(utf8.decoder).listen(out.write);
    if (step['wait'] != true) {
      _spawned[process.pid] = process;
      return 'spawn pid=${process.pid}';
    }
    final ms = step['timeout_ms'] as int? ?? 120000;
    final code = await process.exitCode
        .timeout(Duration(milliseconds: ms), onTimeout: () {
      process.kill();
      return -1;
    });
    final text = out.toString().trim();
    final tail =
        text.length > 600 ? text.substring(text.length - 600) : text;
    if (code != 0) throw StateError('spawn exit=$code $tail');
    return 'spawn exit=0 $tail';
  }

  Future<String> spawnStop(Map<String, dynamic> step) async {
    final pid = step['pid'] as int?;
    final targets = pid == null ? [..._spawned.keys] : [pid];
    for (final p in targets) {
      final process = _spawned.remove(p);
      if (process == null) continue;
      process.kill();
      await process.exitCode.timeout(const Duration(seconds: 5),
          onTimeout: () => -1);
    }
    return 'spawn_stop ${targets.join(',')}';
  }
}

/// A take played as a microphone, 20 ms at a time; it ends when the take does.
class _TakePcmBackend implements MicPcmBackend {
  _TakePcmBackend(this._pcm);

  static const _chunk = 1920;
  final Uint8List _pcm;

  @override
  Future<Stream<Uint8List>> open({
    String? deviceId,
    required int sampleRate,
    void Function(String message)? log,
  }) async =>
      Stream.periodic(
        const Duration(milliseconds: 20),
        (i) => Uint8List.sublistView(_pcm, i * _chunk, (i + 1) * _chunk),
      ).take(_pcm.length ~/ _chunk);

  @override
  Future<void> close() async {}
}
