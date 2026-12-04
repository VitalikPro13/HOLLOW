import 'dart:io';

import 'package:flutter/foundation.dart';

import 'mobile_screen_audio_renderer.dart';
import 'recording_service.dart';
import 'screen_audio_renderer.dart';

/// Common interface for the platform receivers of screen-share audio.
///
/// Desktop decodes and plays via an out-of-process exe; mobile decodes Opus in
/// Rust and plays via a native media-path sink. Both consume the same
/// data-channel payload (`[seq:4 LE][opus_bytes...]`) and share the
/// start/push/stop lifecycle, so the providers stay platform-agnostic.
abstract class ScreenAudioReceiver {
  Future<bool> start();
  void pushPacket(Uint8List packet);
  Future<void> stop();

  /// Sets the playback gain target (0.0..=1.0). The sink ramps toward it so
  /// changes are click-free. Driven by [ShareAudioLevel], never called with
  /// raw UI values directly.
  void setGain(double gain);

  /// Pick the receiver for the current platform.
  factory ScreenAudioReceiver.forPlatform() {
    if (Platform.isAndroid || Platform.isIOS) {
      return _MobileAdapter(MobileScreenAudioRenderer());
    }
    return _DesktopAdapter(ScreenAudioRenderer());
  }

  /// Test seam: the desktop receiver around a stand-in renderer.
  @visibleForTesting
  factory ScreenAudioReceiver.desktopFor(ScreenAudioRenderer inner) =>
      _DesktopAdapter(inner);
}

class _DesktopAdapter implements ScreenAudioReceiver {
  _DesktopAdapter(this._inner);
  final ScreenAudioRenderer _inner;

  /// Names this share's sound to a running recording (macOS mixes it in).
  late final String _recordingKey = 'share-${identityHashCode(this)}';

  /// Silent until the share's level is attached, so a recording never hears
  /// a share louder than we do (deafened, volume at 0).
  double _gain = 0.0;

  @override
  Future<bool> start() async {
    final ok = await _inner.start();
    if (!ok) RecordingService.instance.shareEnded(_recordingKey);
    return ok;
  }

  @override
  void pushPacket(Uint8List packet) {
    _inner.pushPacket(packet);
    // Only what the helper plays, at the level it plays it.
    if (!_inner.isActive || _gain <= 0) return;
    RecordingService.instance.sharePacket(_recordingKey, packet, _gain);
  }

  @override
  Future<void> stop() {
    RecordingService.instance.shareEnded(_recordingKey);
    return _inner.stop();
  }

  @override
  void setGain(double gain) {
    _gain = gain.isNaN ? 0.0 : gain.clamp(0.0, 1.0).toDouble();
    _inner.setGain(gain);
  }
}

class _MobileAdapter implements ScreenAudioReceiver {
  _MobileAdapter(this._inner);
  final MobileScreenAudioRenderer _inner;

  @override
  Future<bool> start() => _inner.start();
  @override
  void pushPacket(Uint8List packet) => _inner.pushPacket(packet);
  @override
  Future<void> stop() => _inner.stop();
  @override
  void setGain(double gain) => _inner.setGain(gain);
}
