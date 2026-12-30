/// Our own camera in Settings, outside any call: opened through the same door
/// and with the same blur as a call's, so the picture is the one others get.
library;

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

import 'camera_blur.dart';
import 'camera_lane.dart';
import 'camera_open.dart';
import 'camera_quality.dart';

enum CameraPreviewState { closed, opening, open }

class CameraPreview extends ChangeNotifier {
  CameraPreview({
    required this.deviceFor,
    required this.modeFor,
    required this.blurFor,
    required this.onBlur,
    required this.onProblem,
    this.log,
  });

  final Future<String?> Function() deviceFor;
  final Future<CameraMode> Function() modeFor;
  final Future<bool> Function() blurFor;
  final void Function(CameraBlurLive? live) onBlur;
  final void Function(CameraBlurProblem problem) onProblem;
  final void Function(String line)? log;

  late final CameraLane _camera = CameraLane(log: log);
  late final CameraBlur _blur = CameraBlur(
    onLive: onBlur,
    onProblem: onProblem,
    onDead: (id) {
      final failure = _blur.failureOf(id);
      if (failure == null) return;
      onProblem(failure);
      unawaited(close());
    },
    onReading: (reading) {
      // Nobody is sent this picture, so only a slower camera helps.
      if (_camera.noteBlur(reading, viewers: 0) != CameraAdvice.reopen) {
        return false;
      }
      unawaited(open());
      return true;
    },
    log: log,
  );

  var _state = CameraPreviewState.closed;
  CameraPreviewState get state => _state;

  /// Set while [state] is open.
  RTCVideoRenderer? get renderer => _renderer;
  RTCVideoRenderer? _renderer;
  MediaStream? _stream;

  /// Each open and close makes the ones before it void.
  int _turn = 0;
  Future<void> _last = Future.value();
  bool _disposed = false;

  /// Opens the chosen camera as a call would, again when it already runs.
  /// False when there is none; a camera kept off for want of blur is told by
  /// [onProblem].
  Future<bool> open() {
    final turn = ++_turn;
    if (_state == CameraPreviewState.closed) _show(CameraPreviewState.opening);
    return _queue(() => _open(turn));
  }

  Future<void> close() {
    _turn++;
    _show(CameraPreviewState.closed);
    return _freeNow();
  }

  /// Not behind an open that may hang: the camera goes off at once. The next
  /// open still waits for it.
  Future<void> _freeNow() {
    final freed = _free();
    unawaited(_queue(() => freed));
    return freed;
  }

  /// The person's press, or with [pressed] false the saved choice read late, as
  /// in a call.
  Future<void> setBlur(bool on, {bool pressed = true}) async {
    await (pressed ? _blur.choose(on) : _blur.loaded(on));
    if (_blur.wanted || _camera.blurOff() == CameraAdvice.none) return;
    // Behind an open under way, which may still be a slower camera's.
    await _queue(() async {
      if (_state == CameraPreviewState.open && _camera.needsReopen) {
        unawaited(open().catchError((_) => false));
      }
    });
  }

  Future<T> _queue<T>(Future<T> Function() body) {
    final run = _last.catchError((_) {}).then((_) => body());
    _last = run.then((_) {}, onError: (_) {});
    return run;
  }

  Future<bool> _open(int turn) async {
    if (turn != _turn || _disposed) return true;
    try {
      return await _openNow(turn);
    } catch (e) {
      log?.call('The camera check failed: $e');
      if (turn != _turn || _disposed) return true;
      await _free();
      _show(CameraPreviewState.closed);
      return false;
    }
  }

  Future<bool> _openNow(int turn) async {
    bool current() => turn == _turn && !_disposed;
    final starting = _state == CameraPreviewState.opening;
    await _free();
    await _camera.refresh(modeFor);
    await _blur.refresh(blurFor, starting: starting);
    String? device;
    try {
      device = await deviceFor();
    } catch (e) {
      log?.call('The chosen camera could not be read, using the default: $e');
    }
    if (!current()) return true;
    _blur.wanted ? _camera.blurStarts() : _camera.blurOff();
    final target = _camera.modeToOpen(device ?? 'front');
    final (camera: opened, :noBlur) = await openCameraCapture(
      blur: _blur,
      modes: [target, const CameraMode(CameraResolution.p480)],
      deviceId: device,
      maxFps: _camera.captureFps,
      current: current,
      log: log,
    );
    if (opened == null) {
      if (!current()) return true;
      if (noBlur) {
        _blur.refused(starting
            ? CameraBlurProblem.notStarted
            : CameraBlurProblem.stopped);
      }
      _show(CameraPreviewState.closed);
      return false;
    }
    _stream = opened.stream;
    _camera.opened(opened.mode, device ?? 'front', fps: opened.fps);
    _blur.running = true;
    final renderer = RTCVideoRenderer();
    await renderer.initialize();
    if (!current()) {
      unawaited(renderer.dispose().catchError((_) {}));
      await _free();
      return true;
    }
    _renderer = renderer;
    renderer.srcObject = opened.stream;
    // Opened again it was open all along, and its page still waits for a picture.
    if (_state == CameraPreviewState.open) notifyListeners();
    _show(CameraPreviewState.open);
    return true;
  }

  Future<void> _free() async {
    final stream = _stream;
    final renderer = _renderer;
    _stream = null;
    _renderer = null;
    if (renderer != null) {
      // The screen lets go of it first.
      if (!_disposed) notifyListeners();
      try {
        renderer.srcObject = null;
      } catch (_) {}
    }
    if (stream != null) {
      await closeCameraCapture(_blur, stream);
      _camera.closed();
    }
    // Nothing waits for it: the camera is what has to be off.
    if (renderer != null) {
      unawaited(renderer.dispose().catchError((_) {}));
    }
  }

  void _show(CameraPreviewState state) {
    if (_state == state || _disposed) return;
    _state = state;
    notifyListeners();
  }

  @override
  void dispose() {
    _turn++;
    _disposed = true;
    unawaited(_freeNow());
    super.dispose();
  }
}
