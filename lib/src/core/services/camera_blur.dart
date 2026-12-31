/// The background blur of our own camera (#31): what the person wants, what
/// native says is in force, and the watch over a running filter.
///
/// The promise: while blur is on, no clear picture leaves this device,
/// whatever fails. Native holds a picture its filter did not pass; this side
/// never takes "on" for granted, and no error here ever turns blur off.
library;

import 'dart:async';
import 'dart:io' show Platform;
import 'dart:math' as math;

import 'package:flutter/widgets.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

/// Native's word for a camera that cannot blur. getUserMedia's error reaches
/// Dart as text without its code, so it is looked for in the text.
const String kBlurUnavailable = 'blur_unavailable';

/// Every number of the blur's Dart side in one place: they get measured on
/// real phones.
abstract final class CameraBlurPace {
  static const Duration reading = Duration(seconds: 1);

  /// How long native may take to answer a switch before the camera goes off.
  static const Duration switchWait = Duration(seconds: 3);

  /// Longer than one [reading]: opening a second camera holds Android's
  /// platform thread for a while.
  static const Duration readingWait = Duration(seconds: 3);

  /// Readings in a row that never came.
  static const int lostReadings = 2;

  /// The camera gives pictures and none gets through the filter.
  static const Duration noPicture = Duration(seconds: 1);

  /// The camera itself gives nothing, behind a filter that still answers.
  static const Duration cameraQuiet = Duration(seconds: 5);

  /// Pictures a second a slow device is asked for, one after the other, before
  /// a picture blurred as a whole is accepted.
  static const List<int> rates = [30, 20, 15];

  /// The part of the time between two pictures the filter may take before the
  /// next rate is tried. The filter itself gives up at 0.40.
  static const double slowShare = 0.33;

  /// Readings a new rate gets to show in the filter's average.
  static const int rateReadings = 3;
}

/// Why everything is blurred, the person included.
enum CameraBlurTrouble { none, tooSlow, noPerson }

/// Something the person has to be told.
enum CameraBlurProblem {
  /// The camera they turned on was not opened: it would have sent a clear
  /// picture.
  notStarted,

  /// The camera they picked was not opened, the one that ran runs on.
  kept,

  /// A running camera goes off: its filter failed.
  stopped,

  /// A running camera goes off: it gave no picture any more.
  quiet,

  /// The whole picture is blurred: this device is too slow.
  tooSlow,

  /// The whole picture is blurred: nobody is found in it.
  noPerson,
}

/// What a running camera does right now, as native answered it.
@immutable
class CameraBlurLive {
  const CameraBlurLive({
    required this.on,
    this.working = false,
    bool? wanted,
    this.trouble = CameraBlurTrouble.none,
  }) : wanted = wanted ?? (working ? !on : on);

  final bool on;

  /// A press native has not answered yet, or not as asked.
  final bool working;

  /// What the camera is told to do; the next press is the other way.
  final bool wanted;
  final CameraBlurTrouble trouble;

  @override
  bool operator ==(Object other) =>
      other is CameraBlurLive &&
      other.on == on &&
      other.working == working &&
      other.wanted == wanted &&
      other.trouble == trouble;

  @override
  int get hashCode => Object.hash(on, working, wanted, trouble);

  @override
  String toString() => 'blur ${on ? 'on' : 'off'}'
      '${working ? ', turning ${wanted ? 'on' : 'off'}' : ''} ${trouble.name}';
}

/// One `cameraBlurStats` answer.
@immutable
class CameraBlurReading {
  const CameraBlurReading({
    required this.on,
    this.level = 0,
    this.trouble = CameraBlurTrouble.none,
    this.wants30 = false,
    this.msAverage = 0,
    this.sent = 0,
    this.held = 0,
    this.msSinceSent = -1,
  });

  final bool on;

  /// 1 full, 2 a smaller picture, 3 everything blurred; 0 with no filter.
  final int level;
  final CameraBlurTrouble trouble;
  final bool wants30;
  final double msAverage;

  /// Pictures that left the camera, and pictures the filter kept back.
  final int sent;
  final int held;

  /// -1 while none has left yet.
  final int msSinceSent;

  /// Null for an answer that does not say whether blur is on.
  static CameraBlurReading? of(Object? answer) {
    if (answer is! Map) return null;
    final on = answer['on'];
    if (on is! bool) return null;
    num n(String key, num other) => switch (answer[key]) {
          final num v => v,
          _ => other,
        };
    return CameraBlurReading(
      on: on,
      level: n('level', 0).toInt(),
      trouble: switch (n('trouble', 0).toInt()) {
        0 => CameraBlurTrouble.none,
        2 => CameraBlurTrouble.noPerson,
        _ => CameraBlurTrouble.tooSlow,
      },
      wants30: n('wants30', 0) != 0,
      msAverage: n('msAverage', 0).toDouble(),
      sent: n('sent', 0).toInt(),
      held: n('held', 0).toInt(),
      msSinceSent: n('msSinceSent', -1).toInt(),
    );
  }
}

/// The blur of one owner's camera: a call, a room or the preview in Settings.
/// `openCameraCapture` hands it every camera it opened; the owner says when one
/// runs, flips and is let go.
class CameraBlur {
  CameraBlur({
    required this.onLive,
    required this.onProblem,
    required this.onDead,
    required this.onReading,
    this.onWaived,
    this.log,
  });

  /// The running camera's state moved; null while none runs.
  final void Function(CameraBlurLive? live) onLive;

  final void Function(CameraBlurProblem problem) onProblem;

  /// The camera with this track id has to go off; nothing of the room leaves it
  /// any more. Said again with every reading until it has. The owner asks
  /// [failureOf] once it holds the camera: another one may run by then.
  final void Function(String id) onDead;

  /// The person lets this call or room see them without blur, or that ended.
  final void Function(bool waived)? onWaived;

  /// A reading of a working filter. True when the owner is doing something
  /// about its speed, so the person need not be told yet.
  final bool Function(CameraBlurReading reading) onReading;

  final void Function(String line)? log;

  static final _clock = Stopwatch()..start();

  @visibleForTesting
  static Duration Function()? debugNow;
  static Duration get _now => debugNow?.call() ?? _clock.elapsed;

  /// Whether the operating system may have taken the camera away: only phones
  /// stop it for an app that is off the screen, or behind a system prompt.
  @visibleForTesting
  static bool? debugOffScreen;
  static bool get _offScreen {
    if (debugOffScreen != null) return debugOffScreen!;
    if (!Platform.isAndroid && !Platform.isIOS) return false;
    final state = WidgetsBinding.instance.lifecycleState;
    return state != null && state != AppLifecycleState.resumed;
  }

  bool _wanted = false;
  int _presses = 0;
  bool _waived = false;
  final _cameras = <String, _Camera>{};
  bool _running = false;
  int _flips = 0;
  bool _toldTrouble = false;
  CameraBlurLive? _live;
  Timer? _timer;
  bool _looking = false;

  /// What the person wants now.
  bool get wanted => _wanted;

  /// Takes the saved choice before a capture. A press that lands while it
  /// loads is the newer word. [starting] = the person turns the camera on now;
  /// a camera that only changes keeps its blur whatever was loaded.
  Future<void> refresh(Future<bool> Function()? ask,
      {required bool starting}) async {
    if (ask == null || _waived) return;
    final before = _presses;
    bool saved;
    try {
      saved = await ask();
    } catch (_) {
      saved = true;
    }
    if (before == _presses && (saved || starting)) _wanted = saved;
  }

  /// The person's own press, in force on every open camera when this returns,
  /// or refused: then the camera goes off, for "off" through the watch. Never
  /// waits for a capture or a sender.
  Future<void> choose(bool on) {
    _waive(false);
    return _choose(on);
  }

  /// A saved choice that could only be read now. It turns blur on, never off:
  /// nobody pressed anything.
  Future<void> loaded(bool on) async {
    if (on && !_wanted && !_waived) await _choose(true);
  }

  /// The person's own press for no blur in this call or room, whatever is
  /// saved; it counts until [ended].
  Future<void> waive() {
    _waive(true);
    return _choose(false);
  }

  void _waive(bool on) {
    if (_waived == on) return;
    _waived = on;
    onWaived?.call(on);
  }

  Future<void> _choose(bool on) async {
    _presses++;
    if (on != _wanted) _toldTrouble = false;
    _wanted = on;
    final told = [
      for (final c in _cameras.values.toList())
        if (c.inForce != on || c.asking) _tell(c, pressed: true),
    ];
    _publish();
    await Future.wait(told);
  }

  /// A camera was opened with blur [inForce], before anybody sees it. False
  /// when its filter does not do what is wanted by now: it must be closed.
  Future<bool> take(MediaStreamTrack track, {required bool inForce}) async {
    final id = track.id;
    if (id == null) return !_wanted;
    final c = _cameras[id] = _Camera(track, inForce: inForce, since: _now);
    while (c.inForce != _wanted) {
      if (!await _tell(c)) {
        _forget(c);
        return false;
      }
      if (!identical(_cameras[id], c)) return false;
    }
    c.opening = false;
    return true;
  }

  /// Whether the owner's camera is on. A Linux camera stays open while off.
  set running(bool value) {
    _running = value;
    if (value) {
      for (final c in _cameras.values) {
        c.restart(_now, held: true);
      }
    }
    _publish();
  }

  /// Says the wish again before a paused camera runs on: false when the filter
  /// will not follow, and the camera stays off.
  Future<bool> confirm() async {
    for (final c in _cameras.values.toList()) {
      if (!_wanted && c.inForce == false && !c.asking) continue;
      do {
        if (!await _tell(c)) {
          onProblem(CameraBlurProblem.notStarted);
          return false;
        }
      } while (identical(_cameras[c.id], c) && c.inForce != _wanted);
    }
    for (final c in _cameras.values) {
      c.failed = null;
    }
    return true;
  }

  /// Runs a lens change. Its pictures are held back until the new lens runs,
  /// which is no failure.
  Future<T> flipping<T>(Future<T> Function() flip) async {
    _flips++;
    try {
      return await flip();
    } finally {
      _flips--;
      for (final c in _cameras.values) {
        c.restart(_now);
      }
    }
  }

  /// [stream] is about to be stopped. Called for every stream an owner frees;
  /// one that is no camera of ours changes nothing.
  void released(MediaStream stream) {
    for (final track in stream.getTracks()) {
      final c = _cameras[track.id];
      if (c != null) _forget(c);
    }
  }

  /// The call or room is over: the next one tells and asks the person anew.
  void ended() {
    _toldTrouble = false;
    _waive(false);
  }

  /// A camera was not opened for want of blur, which [problem] tells.
  void refused(CameraBlurProblem problem) {
    // The one that should run on is on its way off itself, and says so.
    if (problem == CameraBlurProblem.kept &&
        _cameras.values.any((c) => c.failed != null)) {
      return;
    }
    onProblem(problem);
  }

  /// Why the camera with this track id has to go off; null when it does not, or
  /// is nobody's any more.
  CameraBlurProblem? failureOf(String id) => _cameras[id]?.failed;

  void _forget(_Camera c) {
    if (!identical(_cameras[c.id], c)) return;
    _cameras.remove(c.id);
    if (_cameras.isEmpty) _running = false;
    _publish();
  }

  /// Tells native what is wanted now. False when it will not, true also when a
  /// newer press or a closed camera made the question void.
  Future<bool> _tell(_Camera c, {bool pressed = false}) async {
    final on = _wanted;
    final turn = ++c.turn;
    c.asking = true;
    if (pressed) c.pressed = true;
    bool? now;
    try {
      now = await Helper.cameraBlurSet(c.id, on: on)
          .timeout(CameraBlurPace.switchWait);
    } catch (e) {
      log?.call('Blur ${on ? 'on' : 'off'} was refused: $e');
    }
    if (!identical(_cameras[c.id], c) || turn != c.turn) return true;
    c.asking = c.pressed = false;
    if (now != on) {
      c.inForce = null;
      _publish();
      // No answer to "on" may mean clear pictures go on, so the camera ends
      // now. At a refused "off" a picture hangs in the filter and none leaves:
      // the watch goes on, and tries again or ends the camera.
      if (on) _fail(c, 'the filter would not switch on');
      return false;
    }
    if (c.inForce != on) {
      c
        ..inForce = on
        ..trouble = CameraBlurTrouble.none
        ..restart(_now);
      log?.call('Blur is ${on ? 'on' : 'off'}');
    }
    _publish();
    return true;
  }

  void _fail(_Camera c, String why,
      [CameraBlurProblem problem = CameraBlurProblem.stopped]) {
    // Not running yet, or paused: whoever opens or resumes it says so.
    if (c.opening || !_running) return;
    if (c.failed == null) {
      c.failed = problem;
      log?.call('The camera goes off: $why');
      // Its owner may wait for its turn, and native may be sending the room.
      // For a camera's track the plugin does this before it answers, on every
      // platform (only a microphone's is queued): black from here on.
      c.track.enabled = false;
    }
    onDead(c.id);
  }

  Iterable<_Camera> get _shown => _cameras.values.where((c) => !c.opening);

  void _publish() {
    final shown = _shown;
    final live = !_running || shown.isEmpty
        ? null
        : CameraBlurLive(
            on: shown.every((c) => c.inForce == true),
            working: shown.any((c) => c.pressed || c.inForce != _wanted),
            wanted: _wanted,
            trouble: _wanted ? shown.last.trouble : CameraBlurTrouble.none,
          );
    if (live == null || !_wanted && shown.every((c) => c.inForce == false)) {
      _timer?.cancel();
      _timer = null;
    } else {
      _timer ??= Timer.periodic(
          CameraBlurPace.reading, (_) => unawaited(_look()));
    }
    if (live == _live) return;
    _live = live;
    onLive(live);
  }

  Future<void> _look() async {
    if (_looking || _flips > 0) return;
    _looking = true;
    try {
      for (final c in _shown.toList()) {
        await _lookAt(c);
      }
    } finally {
      _looking = false;
    }
  }

  Future<void> _lookAt(_Camera c) async {
    final turn = c.turn;
    CameraBlurReading? r;
    try {
      r = CameraBlurReading.of(await Helper.cameraBlurStats(c.id)
          .timeout(CameraBlurPace.readingWait));
    } catch (_) {}
    // A switch, a flip or the end of the camera makes the answer an old one.
    if (!_running ||
        !identical(_cameras[c.id], c) ||
        turn != c.turn ||
        c.asking ||
        _flips > 0 ||
        c.inForce == false ||
        _wanted && c.inForce == null) {
      return;
    }
    if (c.failed != null) return onDead(c.id);
    if (r == null) {
      if (++c.unheard >= CameraBlurPace.lostReadings) {
        _fail(c, 'its filter does not answer');
      }
      return;
    }
    c.unheard = 0;
    final silence = c.judge(r, _now, offScreen: _offScreen);
    if (!_wanted) {
      // "Off" was refused, or its answer never came.
      if (r.on && silence != _Silence.none) {
        return _fail(c, 'a picture hangs in its filter');
      }
      await _tell(c);
      return;
    }
    if (!r.on) return _fail(c, 'native says blur is off');

    switch (silence) {
      case _Silence.none:
        break;
      case _Silence.held:
        return _fail(c, 'no picture gets through its filter');
      case _Silence.long:
        return _fail(c, 'it gives no picture', CameraBlurProblem.quiet);
      case _Silence.asks:
        // A filter that hangs refuses the switch it already made.
        if (!await _tell(c)) return;
    }
    final helped = onReading(r);
    if (!identical(_cameras[c.id], c) || helped) return;
    c.trouble = r.trouble;
    if (r.trouble != CameraBlurTrouble.none && !_toldTrouble) {
      _toldTrouble = true;
      onProblem(r.trouble == CameraBlurTrouble.tooSlow
          ? CameraBlurProblem.tooSlow
          : CameraBlurProblem.noPerson);
    }
    _publish();
  }
}

enum _Silence { none, asks, held, long }

class _Camera {
  _Camera(this.track, {required bool this.inForce, required Duration since})
      : _since = since,
        _looked = since;

  final MediaStreamTrack track;
  String get id => track.id!;

  /// As native last answered; null once it refused a switch: it may hold every
  /// picture back, so the next press is told whatever it says.
  bool? inForce;
  bool opening = true;
  bool asking = false;

  /// The question under way is a press, not the watch's own.
  bool pressed = false;

  /// Set until the camera is closed, or on Linux resumed.
  CameraBlurProblem? failed;
  int turn = 0;
  int unheard = 0;
  CameraBlurTrouble trouble = CameraBlurTrouble.none;

  /// Silence counts from here at the earliest.
  Duration _since;

  /// When the last reading came.
  Duration _looked;

  /// [CameraBlurReading.held] at the last reading; null = not known.
  int? _held = 0;

  /// Readings in a row that found more pictures held back.
  int _refusals = 0;

  /// What was missing up to now was no failure; [held] = what was held back
  /// may still be one.
  void restart(Duration now, {bool held = false}) {
    _since = _looked = now;
    _refusals = 0;
    if (!held) _held = null;
  }

  _Silence judge(CameraBlurReading r, Duration now,
      {required bool offScreen}) {
    // No reading for so long: the computer slept, not the camera.
    final slept = now - _looked > CameraBlurPace.cameraQuiet;
    _looked = now;
    if (slept) restart(now);
    // One picture held back just before the camera went quiet is not a filter
    // that refuses them.
    _refusals = r.held > (_held ?? r.held) ? _refusals + 1 : 0;
    _held = r.held;
    final waited = (now - _since).inMilliseconds;
    final gap = r.msSinceSent < 0 ? waited : math.min(r.msSinceSent, waited);
    if (gap <= CameraBlurPace.noPicture.inMilliseconds) return _Silence.none;
    if (_refusals >= 2) return _Silence.held;
    if (offScreen) {
      _since = now;
      return _Silence.none;
    }
    return gap > CameraBlurPace.cameraQuiet.inMilliseconds
        ? _Silence.long
        : _Silence.asks;
  }
}
