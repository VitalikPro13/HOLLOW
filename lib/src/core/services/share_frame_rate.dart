import 'dart:io';

import 'package:flutter/foundation.dart' show visibleForTesting;
import 'package:flutter_webrtc/flutter_webrtc.dart';

import '../../rust/api/network.dart' as network_api;

/// The frame rate a phone shares its screen at.
///
/// [fast] only where the phone encodes the share in hardware. In software a
/// share asked for 60 delivers fewer frames than one asked for 30 (18 against
/// 21 on a Pixel 8 Pro), and gets a coarser picture for it.
abstract final class PhoneShareRate {
  static const int steady = 30;
  static const int fast = 60;

  /// The largest picture a phone share is encoded at.
  static const int _width = 1080;
  static const int _height = 1920;

  /// Test builds only: starts every share at this rate without asking.
  static const int _forcedStart = int.fromEnvironment('HOLLOW_SHARE_START_FPS');

  @visibleForTesting
  static bool? debugOnAndroid;
  static bool get onAndroid => debugOnAndroid ?? Platform.isAndroid;

  /// Test seam: stands in for the platform's answer.
  @visibleForTesting
  static Future<bool> Function()? debugHardware;

  static const Duration _answerWithin = Duration(seconds: 2);

  /// The rate to start a share at; never throws, [steady] when in doubt.
  static Future<int> pick() async {
    if (_forcedStart > 0) return _forcedStart;
    // The iPhone's broadcast extension paces the capture to 30 itself.
    if (!onAndroid) return steady;
    var hardware = false;
    try {
      hardware = await (debugHardware?.call() ??
              Helper.hardwareVp8Encodes(
                  width: _width, height: _height, fps: fast))
          .timeout(_answerWithin);
    } catch (e) {
      network_api
          .logFromDart(message: '[HOLLOW-SCREEN] Encoder question failed: $e')
          .catchError((_) {});
    }
    final fps = hardware ? fast : steady;
    network_api
        .logFromDart(
            message: '[HOLLOW-SCREEN] Phone share starts at $fps fps '
                '(hardware VP8 at $fast: $hardware)')
        .catchError((_) {});
    return fps;
  }
}

/// The quality label of a share, "1080p60". Named by the SHORT side, so a
/// portrait phone (1080x1920) reads 1080p.
String shareQualityLabel(int width, int height, int fps) {
  const names = {360: '360p', 480: '480p', 720: '720p', 1080: '1080p', 1440: '1440p', 2160: '4K'};
  final shortSide = height < width ? height : width;
  return '${names[shortSide] ?? '${shortSide}p'}$fps';
}

/// Notices that an outgoing share is really encoded in software, from the
/// stats reading its leg already takes.
///
/// The phone's answer before the share is a promise: libwebrtc falls back to
/// libvpx when the hardware encoder fails to start or breaks mid-share.
class SoftwareEncoderWatch {
  /// Readings in a row that must agree. A leg is read once a second, and the
  /// encoder may be made again right after the connect.
  static const int _readings = 3;

  static final RegExp _software = RegExp(
      r'libvpx|libaom|openh264|c2\.android\.|omx\.google\.',
      caseSensitive: false);

  final Map<String, num> _encoded = {};
  int _agreed = 0;
  bool _fired = false;

  /// The software encoder's name, ONCE, at the reading that settles it.
  String? note(Iterable<StatsReport> stats) {
    if (_fired) return null;
    var judged = false;
    String? software;
    for (final r in stats) {
      final v = r.values;
      if (r.type != 'outbound-rtp') continue;
      if ((v['kind'] ?? v['mediaType']) != 'video') continue;
      final frames = v['framesEncoded'];
      if (frames is! num) continue;
      final before = _encoded[r.id];
      _encoded[r.id] = frames;
      // A layer that is off or paused encodes nothing and still reports the
      // encoder it had last.
      if (v['active'] == false || before == null || frames <= before) continue;
      final verdict = _isSoftware(v);
      if (verdict == null) continue;
      judged = true;
      if (verdict) software = '${v['encoderImplementation'] ?? 'unnamed'}';
    }
    if (!judged) return null;
    if (software == null) {
      _agreed = 0;
      return null;
    }
    if (++_agreed < _readings) return null;
    _fired = true;
    return software;
  }

  /// Null while the reading names no encoder.
  ///
  /// The name comes first: both layers of a simulcast leg report the encoders
  /// of all ACTIVE layers in one name, and are power efficient when any is.
  static bool? _isSoftware(Map<dynamic, dynamic> v) {
    final name = v['encoderImplementation'];
    if (name is String && _software.hasMatch(name)) return true;
    final efficient = v['powerEfficientEncoder'];
    if (efficient is bool) return !efficient;
    return name is String && name.isNotEmpty && name != 'unknown'
        ? false
        : null;
  }
}
