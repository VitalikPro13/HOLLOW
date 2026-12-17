import 'dart:async';
import 'dart:io';
import 'dart:typed_data';

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart' as webrtc;
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/services/input_gate.dart';
import 'package:hollow/src/core/services/mic_level_capture.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/voice/voice_chain_settings.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

/// The desktop microphone test: record a sentence from the raw device, render
/// it offline through the voice chain as set, then play either take. Shared by
/// Settings > Audio and the Customize dialog, so one test holds the mic.
///
/// The take is recorded outside any call (no WebRTC session), so the call's
/// chain never runs during it; the processed take is an offline render, and a
/// settings change while a take is held renders it again.
class MicTestController extends ChangeNotifier {
  /// Whether a call or voice room holds the mic and the capture chain.
  final bool Function() inCall;

  /// The microphone picked in Settings (null = the system default).
  final String? Function() inputDeviceId;

  /// The picked microphone's name for an error line, quoted, or null.
  final String? Function(String? id) deviceName;

  /// The chain as set now.
  final VoiceChainSettings Function() settings;

  /// Where messages for the person go (a toast on the page).
  final void Function(String message, HollowToastType type) notify;

  MicTestController({
    required this.inCall,
    required this.inputDeviceId,
    required this.deviceName,
    required this.settings,
    required this.notify,
  });

  /// Renders a take through the chain. Swappable in tests.
  @visibleForTesting
  static Future<bool> Function(String inPath, String outPath, VoiceChainSettings s)
      render = renderVoiceTake;

  /// Where takes are written. Swappable in tests.
  @visibleForTesting
  static String Function() tempDir =
      () => '$hollowDataDir${Platform.pathSeparator}temp';

  static const int _recRate = MicLevelCapture.sampleRate;

  bool _recording = false;
  bool _rendering = false;
  bool _reviewing = false;
  bool _processedOk = false;
  bool _disposed = false;

  /// A start or a finish is under way: a second click does nothing.
  bool _starting = false;
  bool _finishing = false;
  MicLevelCapture? _capture;
  BytesBuilder? _pcm;
  String? _rawPath;

  /// The newest finished render of the take; a re-render writes a file of
  /// its own and swaps it in, so the one on screen stays playable meanwhile.
  String? _outPath;
  int _renderSeq = 0;

  /// Bumped when a take is dropped, so a render still running for it lands
  /// nowhere.
  int _take = 0;
  AudioPlayer? _player;
  String? _playingPath;

  /// "Play processed" pressed during a re-render: the new take plays once it
  /// lands, so the file being replaced is never opened.
  bool _playWhenRendered = false;
  Timer? _capTimer;
  Timer? _rerenderTimer;

  /// Highest capture level seen while recording (dBFS; -100 = never), the one
  /// number that separates "the mic delivered nothing" from a recorder bug.
  double _peakDb = MicLevelCapture.silenceDb;

  /// The raw level of the last chunk while recording, for a live meter.
  final ValueNotifier<double> levelDb = ValueNotifier(MicLevelCapture.silenceDb);

  bool get recording => _recording;
  bool get rendering => _rendering;
  bool get reviewing => _reviewing;
  bool get idle => !_recording && !_rendering && !_reviewing;

  /// The mic is taken by the test. A render reads the take from disk and
  /// holds no device, so the threshold bar keeps its mic through one.
  bool get busy => _recording;

  /// A held take is rendered again after a settings change: the review stays
  /// on screen as it is, so a slider drag never moves the page (#203).
  bool get rerendering => _rendering && _reviewing;
  bool get processedOk => _processedOk;
  String? get rawPath => _rawPath;

  String? get processedPath => _processedOk ? _outPath : null;
  String? get playingPath => _playingPath;
  bool get playPending => _playWhenRendered;

  void _changed() {
    if (!_disposed) notifyListeners();
  }

  /// Mic-test diagnostics MUST reach hollow_debug.log: debugPrint alone is
  /// invisible in installed and release builds.
  void _log(String msg) {
    debugPrint('[MIC-TEST] $msg');
    network_api.logFromDart(message: '[MIC-TEST] $msg').catchError((_) {});
  }

  Future<void> start() async {
    // Re-record stays open through a re-render; it drops that render's take.
    if (_recording || (_rendering && !_reviewing) || _starting || _disposed) {
      return;
    }
    _starting = true;
    try {
      await _start();
    } finally {
      _starting = false;
    }
  }

  Future<void> _start() async {
    await stopPlayback();
    discard();
    if (_disposed) return;

    // The test claims the mic and the process-global capture chain, so it
    // refuses while a call or voice channel is live rather than fight for both.
    if (inCall()) {
      notify('Leave the call before running the microphone test.',
          HollowToastType.info);
      return;
    }

    final input = inputDeviceId();
    final s = settings();
    try {
      final buf = BytesBuilder(copy: false);
      _pcm = buf;
      _peakDb = MicLevelCapture.silenceDb;

      // Listening for the overlay pauses while the test holds the mic.
      await overlayMic.yieldToCall(OverlayMicHold.micTest);
      final capture = MicLevelCapture();
      _capture = capture;
      await capture.start(
        deviceId: input,
        log: _log,
        onChunk: (chunk, db) {
          buf.add(chunk);
          if (db > _peakDb) _peakDb = db;
          if (!_disposed) levelDb.value = db;
        },
      );

      _log('start: input=${input ?? "default"} ns=${s.ns.on} '
          'enhance=${s.enhancementOn} leveler=${s.leveler.on} '
          'rawRate=$_recRate');

      // A call that started while the device opened takes the mic.
      if (_disposed || inCall()) {
        _pcm = null;
        await _stopCapture();
        return;
      }
      _recording = true;
      _changed();

      // The leveler needs a few seconds of speech to settle, and the cap
      // stops an abandoned test recording forever.
      _capTimer = Timer(const Duration(seconds: 10), finish);
    } catch (e) {
      await _stopCapture();
      if (_disposed) return;
      notify(
          friendlyError(e,
              fallback: "Couldn't use the microphone. Check it and try again."),
          HollowToastType.error);
    }
  }

  /// Canonical 44-byte-header mono 16-bit WAV wrapper around raw PCM16LE.
  static Uint8List wavFromPcm16(Uint8List pcm, int rate) {
    final header = ByteData(44);
    void ascii(int off, String s) {
      for (var i = 0; i < s.length; i++) {
        header.setUint8(off + i, s.codeUnitAt(i));
      }
    }

    ascii(0, 'RIFF');
    header.setUint32(4, 36 + pcm.length, Endian.little);
    ascii(8, 'WAVE');
    ascii(12, 'fmt ');
    header.setUint32(16, 16, Endian.little);
    header.setUint16(20, 1, Endian.little); // PCM
    header.setUint16(22, 1, Endian.little); // mono
    header.setUint32(24, rate, Endian.little);
    header.setUint32(28, rate * 2, Endian.little);
    header.setUint16(32, 2, Endian.little);
    header.setUint16(34, 16, Endian.little);
    ascii(36, 'data');
    header.setUint32(40, pcm.length, Endian.little);
    return (BytesBuilder(copy: false)
          ..add(header.buffer.asUint8List())
          ..add(pcm))
        .takeBytes();
  }

  /// Stops capture, writes the raw WAV and renders it, then offers both takes.
  Future<void> finish() async {
    if (!_recording || _finishing) return;
    _finishing = true;
    try {
      await _finish();
    } finally {
      _finishing = false;
    }
  }

  Future<void> _finish() async {
    await _stopCapture();
    if (_disposed) return;

    final pcm = _pcm?.takeBytes() ?? Uint8List(0);
    _pcm = null;
    _log('finish: rawBytes=${pcm.length} '
        'peakDb=${_peakDb.toStringAsFixed(1)}');

    if (pcm.length < _recRate ~/ 5) {
      // Under ~100 ms of audio: the capture never really ran. Name the device:
      // a stale Settings pick is the failure a person cannot see otherwise.
      final name = deviceName(inputDeviceId());
      notify(
          'No audio arrived from ${name ?? 'the selected microphone'}. '
          'Check the microphone selected above.',
          HollowToastType.error);
      return;
    }

    final dir = Directory(tempDir());
    if (!dir.existsSync()) dir.createSync(recursive: true);
    final stamp = DateTime.now().millisecondsSinceEpoch;
    final rawPath = '${dir.path}${Platform.pathSeparator}'
        'mic_test_${stamp}_raw.wav';
    File(rawPath).writeAsBytesSync(wavFromPcm16(pcm, _recRate));
    _rawPath = rawPath;
    await _render();
  }

  /// Renders the held take again after a settings change, once the changes
  /// stop for a moment. A change during a render is caught when that render
  /// ends (it compares what it rendered with the settings then).
  void settingsChanged() {
    if (_rawPath == null || _disposed) return;
    _rerenderTimer?.cancel();
    _rerenderTimer = Timer(const Duration(milliseconds: 400), () async {
      if (_rendering || _rawPath == null || _disposed) return;
      await stopPlayback();
      await _render();
    });
  }

  /// A call took the mic: the recording stops at once and is dropped.
  Future<void> cancelForCall() async {
    if (!_recording) return;
    _pcm = null;
    await _stopCapture();
    if (_disposed) return;
    notify('The microphone test stopped because a call started.',
        HollowToastType.info);
  }

  Future<void> _render() async {
    final raw = _rawPath;
    if (raw == null) return;
    final take = _take;
    final out =
        '${raw.substring(0, raw.length - '.wav'.length)}_p${++_renderSeq}.wav';
    final s = settings();
    _rendering = true;
    _changed();
    var ok = false;
    try {
      ok = await render(raw, out, s);
    } catch (e) {
      _log('render failed: $e');
    }
    ok = ok && File(out).existsSync() && File(out).lengthSync() > 44;
    _log('render: ok=$ok ns=${s.ns.on} '
        'enhance=${s.enhancementOn} leveler=${s.leveler.on}');
    final previous = _outPath;
    if (take == _take &&
        !_disposed &&
        previous != null &&
        _playingPath == previous) {
      await stopPlayback();
    }
    if (take != _take || _disposed) {
      _deleteQuietly(out);
      return;
    }
    if (previous != null && previous != out) _deleteQuietly(previous);
    // A failed render leaves no processed take: the old one is not what the
    // settings now send.
    _outPath = ok ? out : null;
    if (!ok) _deleteQuietly(out);
    _processedOk = ok;
    _rendering = false;
    _reviewing = true;
    final playNew = _playWhenRendered && ok;
    _playWhenRendered = false;
    _changed();
    if (playNew) unawaited(play(out));
    if (_rawPath == raw && settings() != s) settingsChanged();
  }

  Future<void> play(String path) async {
    if (rerendering && path == _outPath) {
      await stopPlayback();
      _playWhenRendered = true;
      _changed();
      return;
    }
    await stopPlayback();
    if (_disposed) return;
    final player = AudioPlayer();
    _player = player;
    // Named before the open, so a render landing meanwhile sees what plays.
    _playingPath = path;
    _changed();
    player.onPlayerComplete.listen((_) {
      if (_player != player) return;
      _playingPath = null;
      _changed();
    });
    try {
      await player.play(DeviceFileSource(path));
    } catch (e) {
      _log('play failed: $e');
      if (_player == player) await stopPlayback();
    }
  }

  Future<void> stopPlayback() async {
    final player = _player;
    _player = null;
    if (_playWhenRendered) {
      _playWhenRendered = false;
      _changed();
    }
    if (player != null) {
      try {
        await player.stop();
      } catch (_) {}
      try {
        await player.dispose();
      } catch (_) {}
    }
    if (_playingPath != null) {
      _playingPath = null;
      _changed();
    }
  }

  static void _deleteQuietly(String path) {
    try {
      File(path).deleteSync();
    } catch (_) {}
  }

  /// Drops the held takes and their files, and any render still running for
  /// them.
  void discard() {
    _rerenderTimer?.cancel();
    for (final path in [_rawPath, _outPath]) {
      if (path != null) _deleteQuietly(path);
    }
    _take++;
    _playWhenRendered = false;
    _rawPath = null;
    _outPath = null;
    _processedOk = false;
    if (_reviewing || _rendering) {
      _reviewing = false;
      _rendering = false;
      _changed();
    }
  }

  /// Stops the raw capture and releases the device (any platform backend).
  Future<void> _stopCapture() async {
    _capTimer?.cancel();
    _capTimer = null;
    final capture = _capture;
    _capture = null;
    await capture?.stop();
    overlayMic.release(OverlayMicHold.micTest);
    if (!_disposed) levelDb.value = MicLevelCapture.silenceDb;
    if (_recording) {
      _recording = false;
      _changed();
    }
  }

  @override
  void dispose() {
    _disposed = true;
    _rerenderTimer?.cancel();
    _stopCapture();
    stopPlayback();
    discard();
    levelDb.dispose();
    super.dispose();
  }
}

/// The offline render through the native chain as set, with the input
/// threshold too: "Play processed" is what others hear.
Future<bool> renderVoiceTake(
        String inPath, String outPath, VoiceChainSettings s) =>
    webrtc.Helper.renderVoiceWav(
      inPath: inPath,
      outPath: outPath,
      json: s.toNativeJson(),
      inputGate: InputGate.enabled,
      inputGateDb: InputGate.thresholdDb,
    );

/// "Hear yourself" and its Test microphone button.
class MicTestRow extends StatelessWidget {
  final MicTestController controller;
  const MicTestRow({super.key, required this.controller});

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) => SettingsRow(
        title: 'Hear yourself',
        subtitle: 'Record a sentence and play back exactly what others hear',
        trailing: controller.idle
            ? HollowButton.outline(
                onPressed: controller.start,
                compact: true,
                child: const Text('Test microphone'),
              )
            : null,
      ),
    );
  }
}

/// The test's state while it runs or a take is held; nothing while idle.
class MicTestPanel extends StatelessWidget {
  final MicTestController controller;
  const MicTestPanel({super.key, required this.controller});

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        if (controller.idle) return const SizedBox.shrink();
        return _panel(context);
      },
    );
  }

  Widget _panel(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final lineStyle =
        HollowTypography.bodySmall.copyWith(color: hollow.textSecondary);
    final c = controller;

    if (c.rendering && !c.rerendering) {
      return Padding(
        padding: const EdgeInsets.only(bottom: HollowSpacing.sm),
        child: Row(
          children: [
            const HollowSpinner(),
            const SizedBox(width: HollowSpacing.sm),
            Text('Applying voice processing', style: lineStyle),
          ],
        ),
      );
    }

    final String line;
    final List<Widget> actions;
    if (c.recording) {
      line = 'Recording. Speak a sentence, then stop (10 seconds at most).';
      actions = [
        HollowButton.outline(
          onPressed: c.finish,
          compact: true,
          child: const Text('Stop and review'),
        ),
      ];
    } else {
      Widget playButton(String label, String? path) {
        final active = path != null &&
            (c.playingPath == path ||
                (c.playPending && path == c.processedPath));
        return HollowButton.ghost(
          onPressed: path == null
              ? null
              : active
                  ? c.stopPlayback
                  : () => c.play(path),
          compact: true,
          child: Text(active ? 'Stop' : label),
        );
      }

      // Said on the page itself, not in a toast: a render fails after a
      // settings change too, and "Play processed" stays off until one works.
      line = c.processedOk
          ? 'Processed is what others hear in a call.'
          : 'Voice processing failed. Only the raw recording is available.';
      actions = [
        playButton('Play processed', c.processedPath),
        playButton('Play raw', c.rawPath),
        HollowButton.ghost(
          onPressed: c.start,
          compact: true,
          child: const Text('Re-record'),
        ),
        HollowButton.ghost(
          onPressed: () async {
            await c.stopPlayback();
            c.discard();
          },
          compact: true,
          child: const Text('Discard'),
        ),
      ];
    }

    return Padding(
      padding: const EdgeInsets.only(bottom: HollowSpacing.sm),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: [
          Row(
            children: [
              Flexible(child: Text(line, style: lineStyle)),
              // The slot is always held, so a line that just fits never
              // wraps when a render starts; only a slow render fills it.
              const SizedBox(width: HollowSpacing.sm),
              SizedBox.square(
                dimension: HollowSpinner.dimensionOf(HollowSpinnerSize.small),
                child: c.rerendering ? const HollowSpinner(delayed: true) : null,
              ),
            ],
          ),
          const SizedBox(height: HollowSpacing.sm),
          Wrap(
            spacing: HollowSpacing.sm,
            runSpacing: HollowSpacing.sm,
            children: actions,
          ),
        ],
      ),
    );
  }
}
