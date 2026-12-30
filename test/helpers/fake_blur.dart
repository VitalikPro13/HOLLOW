import 'dart:async';

import 'package:flutter/services.dart';

/// The native blur filter as Dart meets it (.team/CONTRACT_NOTES.md): what a
/// camera answers, and whether its pictures leave clear, blurred or not at all.
class FakeBlur {
  /// `blur_unavailable` for a camera asked to open blurred.
  bool refusesOpen = false;

  /// Stands in for `settings.backgroundBlur`; null = as asked.
  Object? Function(Object? asked)? opensAs;

  /// Runs before a switch answers (a test holds it there).
  Future<void> Function(bool on)? beforeSwitch;

  /// Blur can never be switched on, as with a dead or a missing filter.
  bool dead = false;

  /// A picture hangs inside: native waits a second, then refuses either switch,
  /// and nothing leaves.
  bool hung = false;

  /// No switch is ever answered.
  bool mute = false;

  /// Stands in for the answer of a switch.
  Object? Function(bool on)? switchAnswer;

  /// Stands in for a reading.
  FutureOr<Object?> Function(String id)? readingAnswer;

  Future<void> Function()? duringFlip;

  /// A native side from before the blur.
  bool unknown = false;

  /// `on cam-0`, `off cam-0`, in order.
  final switches = <String>[];
  int readings = 0;

  /// What a getUserMedia named, in order.
  final asked = <Object?>[];
  final _cameras = <String, FakeBlurCamera>{};

  FakeBlurCamera camera(String id) => _cameras[id]!;
  FakeBlurCamera get only => _cameras.values.single;

  /// Open cameras that send pictures as they are.
  List<String> get clear =>
      [for (final e in _cameras.entries) if (!e.value.on) e.key];

  void refuseOrPass(Object? video) {
    final wish = video is Map ? video['backgroundBlur'] : null;
    asked.add(wish);
    if (refusesOpen && wish == true) {
      throw PlatformException(
          code: 'blur_unavailable',
          message: 'blur_unavailable: the filter could not be made');
    }
  }

  Map<String, Object?> opened(String id, Object? video) {
    final wish = video is Map ? video['backgroundBlur'] : null;
    final as = opensAs == null ? wish : opensAs!(wish);
    _cameras[id] = FakeBlurCamera()..on = as == true;
    return {'backgroundBlur': as};
  }

  void closed(String id) => _cameras.remove(id);

  Future<Object?> answer(MethodCall call) async {
    if (unknown) throw MissingPluginException();
    final args = call.arguments as Map;
    final id = '${args['trackId']}';
    if (call.method == 'cameraBlurStats') {
      readings++;
      final instead = readingAnswer;
      if (instead != null) return instead(id);
      return (_cameras[id] ?? _none()).reading;
    }
    final on = args['on'] as bool;
    switches.add('${on ? 'on' : 'off'} $id');
    await beforeSwitch?.call(on);
    final camera = _cameras[id] ?? _none();
    final instead = switchAnswer;
    if (instead != null) return instead(on);
    if (mute) await Completer<void>().future;
    if (on) camera.on = true;
    if (hung) await Future<void>.delayed(const Duration(seconds: 1));
    if (hung || on && dead) _none();
    camera.on = on;
    return {'on': on};
  }

  Never _none() => throw PlatformException(
      code: 'blur_unavailable', message: 'blur_unavailable: no such camera');
}

class FakeBlurCamera {
  bool on = false;
  int level = 1;
  int trouble = 0;
  bool wants30 = false;
  double msAverage = 5;
  int sent = 0;
  int held = 0;
  int msSinceSent = 20;

  Map<String, Object?> get reading => {
        'on': on,
        'level': level,
        'trouble': trouble,
        'wants30': wants30 ? 1 : 0,
        'width': 1280,
        'height': 720,
        'msAverage': msAverage,
        'sent': sent,
        'held': held,
        'msSinceSent': msSinceSent,
      };
}

/// The native side of the running test; `mockNativeMic` makes a new one.
FakeBlur fakeBlur = FakeBlur();
