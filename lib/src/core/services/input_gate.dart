import 'package:flutter/foundation.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

/// The manual input threshold (#160), as the native capture processor holds
/// it. That processor is process-global and on some platforms exists only
/// once WebRTC starts, so the settings land here first and every capture
/// start sends them again ([reapply]).
abstract final class InputGate {
  static bool _enabled = false;
  static double _thresholdDb = -45;

  /// The gate is on: the speaking indicator follows it instead of its own
  /// level rule.
  static bool get enabled => _enabled;
  static double get thresholdDb => _thresholdDb;

  /// Records a setting and applies it live.
  static void update({bool? enabled, double? thresholdDb}) {
    if (enabled != null) _enabled = enabled;
    if (thresholdDb != null) _thresholdDb = thresholdDb;
    reapply().catchError((_) {});
  }

  /// Sends the current setting to the capture processor.
  static Future<void> reapply() => setter(_enabled, _thresholdDb);

  /// The native call. Swappable in tests.
  @visibleForTesting
  static Future<void> Function(bool enabled, double thresholdDb) setter =
      Helper.setInputGate;

  @visibleForTesting
  static void debugReset() {
    _enabled = false;
    _thresholdDb = -45;
    setter = Helper.setInputGate;
  }
}
