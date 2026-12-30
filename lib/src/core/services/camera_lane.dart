/// What one call or room knows about its own camera: the mode it was opened
/// in, what it really gives, and the ladder that follows from both.
///
/// Pure apart from the logger: the call services own the capture and the
/// senders, `link_watchdog.dart` takes the readings.
library;

import 'dart:io' show Platform;
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart' show MediaStreamTrack;

import 'camera_blur.dart';
import 'camera_quality.dart';
import 'video_quality_ladder.dart';

/// One stats reading of our own camera on one leg. Null = the engine did not
/// say, never zero.
@immutable
class CameraReading {
  const CameraReading({
    this.width,
    this.height,
    this.capturedFps,
    this.sentWidth,
    this.sentHeight,
    this.encodedShare,
    this.limitedBy,
  });

  /// The size the camera gives. Windows and Linux never say it: their capture
  /// source has no stats of its own.
  final int? width;
  final int? height;

  /// Frames a second reaching the encoder, so never more than the lowest
  /// frame rate cap among the legs: they share one source.
  final double? capturedFps;

  /// The size the encoder last sent, after the rung's scaling.
  final int? sentWidth;
  final int? sentHeight;

  /// The part of the captured frames that got encoded since the last reading.
  final double? encodedShare;

  /// libwebrtc's own reason for sending less: `bandwidth`, `cpu`, ...
  final String? limitedBy;
}

/// What a reading asks of the service that holds the camera.
enum CameraAdvice {
  none,

  /// Another ladder applies.
  ladder,

  /// This size is too much for the camera: open it one size lower.
  reopen,
}

/// What became of a camera the service opened again by itself.
enum CameraChange {
  /// It rides a new sender: the call owner renegotiates.
  reopened,

  /// It would not open again, or could not be sealed, and is off.
  lost,
}

class CameraLane {
  CameraLane({this.log});

  final void Function(String line)? log;

  @visibleForTesting
  static bool? debugStaysOpen;

  /// Linux opens the camera once per call: closing a V4L2 device races
  /// libwebrtc's capture thread into an abort. A bigger mode waits there for
  /// the next call.
  static bool get deviceStaysOpen => debugStaysOpen ?? Platform.isLinux;

  /// Below this the camera cannot do the size it was opened in. Under the 15
  /// a webcam falls to in a dim room, above the 5 and 10 of a USB 2 camera
  /// that sends 1080p and 720p uncompressed.
  static const double _slowFps = 12;
  static const int _slowReadings = 5;

  /// A smaller size has to bring this much, or the size was not the reason.
  static const double _sizeHelped = 1.5;

  /// The most a camera gives that runs at 30 or 25 when asked for 60.
  static const double _gives30Fps = 40;
  static const double _behindShare = 0.75;
  static const int _rateReadings = 3;

  /// Rounds the processor is given to come back after a step down: libwebrtc
  /// hands frames back one step at a time, ten seconds apart.
  static const int _restRounds = 8;

  /// Sizes this close are the same mode (as in [cameraLadder]).
  static const double _sameSize = 1.05;

  // What this run of the app learned about its cameras, by device.
  static final _sizeLimit = <String, CameraResolution>{};
  static final _slowAt = <String, double>{};
  static final _lightNotSize = <String>{};
  static final _linesOf = <(String, CameraMode), int>{};
  static final _aspectOf = <(String, CameraMode), double>{};

  @visibleForTesting
  static void debugForgetCameras() {
    _sizeLimit.clear();
    _slowAt.clear();
    _lightNotSize.clear();
    _linesOf.clear();
    _aspectOf.clear();
  }

  CameraMode _wanted = const CameraMode(CameraResolution.p480);
  int _choices = 0;

  CameraMode? _opened;
  CameraMode? _refused;
  String _device = '';
  int? _lines;
  double? _aspect;

  /// This capture was asked for 60 and gives 30.
  bool _gives30 = false;

  /// The encoder fell behind at 60: 30 for the rest of the call.
  bool _sends30 = false;

  /// The processor cannot keep up: no bigger picture is sent, and nothing
  /// bigger captured, for the rest of the call. Going back up would only find
  /// the same limit again, picture swinging.
  CameraResolution? _loadSize;
  CameraMode? _loadCapture;

  /// The legs heard in this round of readings, and whether one was too slow.
  /// They share one processor, so the lane counts rounds, never readings.
  final _round = <String>{};
  bool _roundSlow = false;
  int _slowRounds = 0;
  int _rest = 0;
  double _fpsAtStep = 0;

  /// The blur filter of this camera, as last heard.
  bool _blurOn = false;
  int _blurLevel = 0;

  /// The pictures a second the filter can follow, for the rest of the call.
  int? _blurRate;
  int _blurRest = 0;

  /// The rate has to be held at the camera: no viewer's cap slows the filter.
  bool _slowCamera = false;
  int? _openedFps;

  /// This capture's speed at its size is settled.
  bool _speedKnown = false;
  final _legs = <String, _LegReadings>{};

  CameraMode get wanted => _wanted;

  /// The mode the running capture was asked for; null while none runs.
  CameraMode? get openedMode => _opened;

  void choose(CameraMode mode) {
    _wanted = mode;
    _choices++;
  }

  /// Takes the saved choice before a capture. A [choose] that lands while it
  /// loads is the newer word.
  Future<void> refresh(Future<CameraMode> Function()? ask) async {
    if (ask == null) return;
    final before = _choices;
    final saved = await ask();
    if (before == _choices) _wanted = saved;
  }

  static CameraResolution _smaller(CameraResolution a, CameraResolution? b) =>
      b != null && b.index < a.index ? b : a;

  /// The mode to open [device] in: the choice, held to a size this camera and
  /// this processor turned out to manage.
  CameraMode modeToOpen(String device) => CameraMode(
      _smaller(_smaller(_wanted.resolution, _sizeLimit[device]),
          _loadCapture?.resolution),
      _loadCapture?.frameRate ?? _wanted.frameRate);

  /// The most pictures a second the capture may be asked for; null = the
  /// mode's own.
  int? get captureFps => _blurOn && _slowCamera ? _blurRate : null;

  @visibleForTesting
  static bool? debugFiltersBeforeCap;

  /// Apple filters a picture before libwebrtc drops any for the senders'
  /// frame rate caps, so there only a slower camera eases the filter.
  static bool get _filtersBeforeCap =>
      debugFiltersBeforeCap ?? (Platform.isIOS || Platform.isMacOS);

  /// What the blur filter says about its speed. A slow device is asked for
  /// fewer pictures a second before a picture blurred as a whole is accepted.
  /// [viewers] is how many legs carry the camera: with none there is no cap to
  /// hold it to.
  CameraAdvice noteBlur(CameraBlurReading r, {required int viewers}) {
    if (_opened == null) return CameraAdvice.none;
    final before = _blurLevel;
    final wasOn = _blurOn;
    _blurOn = true;
    _blurLevel = r.level;
    if (_blurRest > 0) _blurRest--;
    final rate = math.min(_blurRate ?? 60, _at60 ? 60 : 30);
    final wholeNow = r.level >= 3 && before < 3;
    final busy = r.level == 2 &&
        _blurRest == 0 &&
        r.msAverage * rate / 1000 > CameraBlurPace.slowShare;
    final next = CameraBlurPace.rates
        .where((f) =>
            f < rate && (wholeNow || busy || r.wants30 && f == 30 && rate > 30))
        .firstOrNull;
    final caps = viewers > 0 && !_filtersBeforeCap;
    if (next == null) {
      // Switched on again with a rate learned earlier in this call.
      if (wasOn || _blurRate == null) return CameraAdvice.none;
      return caps ? CameraAdvice.ladder : _easeCamera();
    }
    _blurRate = next;
    _blurRest = CameraBlurPace.rateReadings;
    log?.call('The blur takes ${r.msAverage.toStringAsFixed(1)} ms a picture '
        '(level ${r.level}), $next fps for the rest of the call');
    return caps ? CameraAdvice.ladder : _easeCamera();
  }

  CameraAdvice _easeCamera() {
    if (deviceStaysOpen) return CameraAdvice.ladder;
    _slowCamera = true;
    return CameraAdvice.reopen;
  }

  /// A camera is about to be opened with blur on.
  void blurStarts() => _blurOn = true;

  /// Blur went off: the rate it needed is not held any more.
  CameraAdvice blurOff() {
    if (!_blurOn) return CameraAdvice.none;
    _blurOn = false;
    _blurLevel = 0;
    if (_blurRate == null) return CameraAdvice.none;
    return _openedFps == null ? CameraAdvice.ladder : CameraAdvice.reopen;
  }

  /// A capture of [device] runs. [lines] when the platform says what it
  /// picked; [refused] the mode it would not open in, not asked for again
  /// until the camera starts anew; [fps] the [captureFps] it was opened with,
  /// which may have moved meanwhile.
  void opened(CameraMode mode, String device,
      {int? lines, CameraMode? refused, int? fps}) {
    _opened = mode;
    _refused = refused;
    _openedFps = fps;
    // A new filter, not heard yet.
    _blurLevel = 0;
    _aim(device, lines);
  }

  /// The same capture moved to another lens.
  void flipped(String device) => _aim(device, null);

  void _aim(String device, int? lines) {
    _device = device;
    _lines = lines == null || lines <= 0
        ? _linesOf[(device, _opened!)]
        : _named(lines);
    _aspect = _aspectOf[(device, _opened!)];
    _gives30 = false;
    _speedKnown = false;
    _legs.clear();
    _forgetRounds();
  }

  void _forgetRounds() {
    _round.clear();
    _roundSlow = false;
    _slowRounds = 0;
    _rest = 0;
  }

  void closed() {
    _opened = null;
    _refused = null;
    _openedFps = null;
    _blurLevel = 0;
    _lines = null;
    _aspect = null;
    _gives30 = false;
    _legs.clear();
  }

  void callEnded() {
    closed();
    _sends30 = false;
    _loadSize = null;
    _loadCapture = null;
    _blurOn = false;
    _blurRate = null;
    _blurRest = 0;
    _slowCamera = false;
  }

  /// Whether the running capture has to be opened again. A smaller choice
  /// never needs it: the ladder does that.
  bool get needsReopen {
    final opened = _opened;
    if (opened == null) return false;
    if (_openedFps != captureFps) return true;
    final target = modeToOpen(_device);
    if (target == _refused) return false;
    final limit = _sizeLimit[_device];
    final load = _loadCapture;
    if (load != null &&
        (opened.resolution.index > load.resolution.index ||
            opened.frameRate.index > load.frameRate.index)) {
      return true;
    }
    return target.resolution.index > opened.resolution.index ||
        target.frameRate.index > opened.frameRate.index ||
        limit != null && opened.resolution.index > limit.index;
  }

  bool get _at60 =>
      _wanted.frameRate == CameraFrameRate.fps60 &&
      (_opened ?? _wanted).frameRate == CameraFrameRate.fps60 &&
      !_gives30 &&
      !_sends30 &&
      !(_blurOn && _blurRate != null);

  /// The rungs our camera is sent on to each of [viewers] people.
  List<VideoRung> ladder({int viewers = 1}) {
    final rungs = _fullLadder(viewers);
    final cap = _blurOn ? _blurRate : null;
    return cap == null
        ? rungs
        : [
            for (final r in rungs)
              r.maxFramerate <= cap
                  ? r
                  : VideoRung(
                      label: r.label,
                      scaleDownBy: r.scaleDownBy,
                      maxBitrateBps: r.maxBitrateBps,
                      maxFramerate: cap),
          ];
  }

  List<VideoRung> _fullLadder(int viewers) => cameraLadder(
        CameraMode(_smaller(_wanted.resolution, _loadSize),
            _at60 ? CameraFrameRate.fps60 : CameraFrameRate.fps30),
        viewers: math.max(1, viewers),
        capturedLines: _lines ?? (_opened ?? _wanted).resolution.height,
        capturedAspect: _aspect,
        light: _loadSize == CameraResolution.p480,
      );

  /// Takes one reading of [leg]; [rungs] is what every leg carrying the
  /// camera is held to right now.
  CameraAdvice note(
      String leg, CameraReading r, Map<String, VideoRung> rungs) {
    final opened = _opened;
    if (opened == null) return CameraAdvice.none;
    final seen = _legs.putIfAbsent(leg, _LegReadings.new);
    // The slowest leg paces the one source all of them share.
    final cap = rungs.values
        .map((rung) => rung.isPaused ? 0 : rung.maxFramerate)
        .fold(rungs.isEmpty ? 0 : 1000, math.min);

    var ladderMoved = _takeSize(seen, r, rungs[leg]);
    if (_takeRate(seen, r, cap)) ladderMoved = true;
    if (_tooSlow(seen, r, cap)) return CameraAdvice.reopen;
    final load = _takeLoad(leg, r, rungs, cap);
    if (load != CameraAdvice.none) return load;
    return ladderMoved ? CameraAdvice.ladder : CameraAdvice.none;
  }

  bool _takeSize(_LegReadings seen, CameraReading r, VideoRung? rung) {
    int? lines;
    var aspect = 0.0;
    final w = r.width ?? 0, h = r.height ?? 0;
    final sw = r.sentWidth ?? 0, sh = r.sentHeight ?? 0;
    if (w > 0 && h > 0) {
      lines = cameraLines(w, h);
      aspect = math.max(w, h) / lines;
    } else if (sw > 0 && sh > 0 && rung != null && !rung.isPaused) {
      final sent = cameraLines(sw, sh);
      // Two alike: the first one after a move may still be the old rung's.
      final settled = seen.rung == rung && seen.sent == sent;
      seen
        ..rung = rung
        ..sent = sent;
      if (settled) {
        lines = (sent * rung.scaleDownBy).round();
        aspect = math.max(sw, sh) / sent;
      }
    }
    if (lines == null) return false;
    final reshaped = !_alike(_aspect ?? 16 / 9, aspect);
    // A filter short of time sends a smaller picture, sometimes before we hear
    // so: with blur on a size says nothing about the camera itself.
    if (reshaped) {
      _aspect = aspect;
      if (!_blurOn) _aspectOf[(_device, _opened!)] = aspect;
    }
    final named = _named(lines);
    final known = _lines ?? _opened!.resolution.height;
    if (_alike(known, named)) return reshaped;
    if (!_blurOn) _linesOf[(_device, _opened!)] = named;
    _lines = named;
    log?.call('Camera gives $named lines, asked for $_opened');
    return true;
  }

  static bool _alike(num a, num b) =>
      math.max(a, b) / math.min(a, b) < _sameSize;

  /// [lines] as the standard size it stands for: an estimate from the sent
  /// size is a line or two off, and every move of it would re-scale.
  static int _named(int lines) =>
      CameraResolution.values
          .map((r) => r.height)
          .where((h) => _alike(h, lines))
          .firstOrNull ??
      lines;

  /// 60 that is not there: the camera gives 30, or the encoder cannot follow.
  bool _takeRate(_LegReadings seen, CameraReading r, int cap) {
    if (!_at60 || cap < 60) {
      seen
        ..short = 0
        ..behind = 0;
      return false;
    }
    final fps = r.capturedFps;
    final share = r.encodedShare;
    final slowUplink = r.limitedBy == 'bandwidth';
    // Slowing the source is how libwebrtc eases an overloaded encoder and a
    // full uplink alike: its reason tells both from a camera that has no 60.
    final short =
        !slowUplink && fps != null && fps >= 1 && fps <= _gives30Fps;
    final behind = r.limitedBy == 'cpu' && fps != null && fps >= 1
        ? fps < 60
        : !short && !slowUplink && share != null && share < _behindShare;
    seen
      ..short = short && !behind ? seen.short + 1 : 0
      ..behind = behind ? seen.behind + 1 : 0;
    if (seen.behind >= _rateReadings) {
      _sends30 = true;
      _restAfter(fps);
      log?.call('Camera at 60 fps is more than this device encodes, '
          '30 for the rest of the call');
      return true;
    }
    if (seen.short >= _rateReadings) {
      _gives30 = true;
      log?.call('Camera gives ${fps!.round()} fps, not the 60 asked for');
      return true;
    }
    return false;
  }

  void _restAfter(double? fps) {
    _slowRounds = 0;
    _rest = _restRounds;
    _fpsAtStep = fps ?? 0;
  }

  /// A processor that cannot encode what we send: one size down at a time, and
  /// once even the smallest picture is too much, a smaller capture. A heat or
  /// battery limit that slows a phone late in a call reads the same. At 60 the
  /// rate goes first ([_takeRate] is asked before, and starts the rest).
  CameraAdvice _takeLoad(
      String leg, CameraReading r, Map<String, VideoRung> rungs, int cap) {
    if (!_round.add(leg)) {
      if (!_roundSlow) _slowRounds = 0;
      if (_rest > 0) _rest--;
      _round
        ..clear()
        ..add(leg);
      _roundSlow = false;
    }
    final fps = r.capturedFps;
    if (_roundSlow ||
        fps == null ||
        fps < 1 ||
        r.limitedBy != 'cpu' ||
        fps >= cap * _behindShare) {
      return CameraAdvice.none;
    }
    if (_rest > 0 && fps >= _fpsAtStep * _behindShare) return CameraAdvice.none;
    _roundSlow = true;
    if (++_slowRounds < _rateReadings) return CameraAdvice.none;

    const smallest = CameraResolution.p480;
    final opened = _opened!;
    final lines = _lines ?? opened.resolution.height;
    final sent = rungs.values
        .where((rung) => !rung.isPaused)
        .map((rung) => lines / rung.scaleDownBy)
        .reduce(math.max);
    final size = CameraResolution.values.firstWhere(
        (s) => s.height * _sameSize >= sent,
        orElse: () => CameraResolution.p1080);
    _restAfter(fps);
    if (size != smallest) {
      final lower = _loadSize = CameraResolution.values[size.index - 1];
      log?.call('This device cannot encode the camera at ${size.label} '
          '(${fps.round()} fps), ${lower.label} for the rest of the call');
      return CameraAdvice.ladder;
    }
    final eased = _loadSize != smallest;
    _loadSize = smallest;
    if (opened == const CameraMode(smallest)) {
      return eased ? CameraAdvice.ladder : CameraAdvice.none;
    }
    final lower =
        CameraResolution.values[math.max(0, opened.resolution.index - 1)];
    if (deviceStaysOpen) {
      if (_sizeLimit[_device] == lower) return CameraAdvice.none;
      _sizeLimit[_device] = lower;
    } else {
      _loadCapture = CameraMode(lower);
    }
    log?.call('This device cannot encode even the smallest camera picture '
        '(${fps.round()} fps), opening it at ${lower.label} from '
        '${deviceStaysOpen ? 'the next call' : 'now'} on');
    return CameraAdvice.reopen;
  }

  /// Whether this size is too much for the camera. Judged only on a capture
  /// that was slow from its first frames on, so a light switched off later
  /// never counts; and a smaller size that brings no more frames shows it was
  /// the light, which ends it for this device.
  bool _tooSlow(_LegReadings seen, CameraReading r, int cap) {
    final before = _slowAt[_device];
    if (_speedKnown ||
        _opened!.resolution == CameraResolution.p480 && before == null) {
      return false;
    }
    final fps = r.capturedFps;
    // libwebrtc slows the source for a busy processor or a full uplink too.
    if (fps == null ||
        fps < 1 ||
        cap < 30 ||
        _blurLevel > 1 ||
        r.limitedBy == 'cpu' ||
        r.limitedBy == 'bandwidth') {
      seen.slow.clear();
      return false;
    }
    if (fps >= _slowFps) {
      _speedKnown = true;
      _slowAt.remove(_device);
      return false;
    }
    seen.slow.add(fps);
    // The first one covers the camera's own start.
    if (seen.slow.length <= _slowReadings) return false;
    _speedKnown = true;
    final rate =
        seen.slow.skip(1).reduce((a, b) => a + b) / _slowReadings;
    if (before != null && rate < before * _sizeHelped) {
      _slowAt.remove(_device);
      _sizeLimit.remove(_device);
      _lightNotSize.add(_device);
      return false;
    }
    final size = _opened!.resolution;
    if (size == CameraResolution.p480 || _lightNotSize.contains(_device)) {
      return false;
    }
    _slowAt[_device] = rate;
    final lower = _sizeLimit[_device] =
        CameraResolution.values[size.index - 1];
    log?.call('Camera gives ${rate.toStringAsFixed(1)} fps at ${size.label}, '
        '${lower.label} from ${deviceStaysOpen ? 'the next call' : 'now'} on');
    return true;
  }
}

class _LegReadings {
  VideoRung? rung;
  int? sent;
  int short = 0;
  int behind = 0;
  final slow = <double>[];
}

/// The lines native says it opened [track] in, or null. Windows and Linux only
/// echo what was asked for, so there it is read from the stats instead.
int? cameraLinesOf(MediaStreamTrack track) {
  if (Platform.isWindows || Platform.isLinux) return null;
  try {
    final s = track.getSettings();
    final w = s['width'], h = s['height'];
    return w is int && h is int && w > 0 && h > 0 ? cameraLines(w, h) : null;
  } catch (_) {
    return null;
  }
}
