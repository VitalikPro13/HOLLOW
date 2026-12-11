import 'dart:io';

import 'package:flutter/services.dart';
// ignore: implementation_imports
import 'package:flutter_webrtc/src/native/event_channel.dart'
    show FlutterWebRTCEventChannel;
import 'package:hollow/src/rust/api/network.dart' as network_api;

/// libwebrtc's own warnings and errors, forwarded into hollow_debug.log.
///
/// The engine logs nothing on its own, so an audio device module that fails
/// to initialise (Linux PulseAudio, 2026-09-09) was invisible: calls connected
/// and carried no audio, with no line anywhere saying why.
class WebRtcNativeLog {
  static bool _started = false;

  /// Whether [line] holds key material: the frame cryptor's key derivations
  /// and the ICE password (info), libsrtp's key and salt dumps (verbose). None
  /// is logged at warning and up in the shipped engines; this holds them off
  /// disk on a widened (HOLLOW_WEBRTC_LOG=info) run. The stderr sink in
  /// `flutter_webrtc_base.cc` drops the key derivations.
  static bool carriesKey(String line) => _keyMarkers.any(line.contains);

  static const _keyMarkers = <String>[
    'derived_key',
    'raw_key',
    ' pwd: ',
    'cipher key: ',
    'auth key: ',
    'cipher salt: ',
    ' SALT = ',
    ': key: ',
  ];

  /// Desktop and iPhone (the shared darwin plugin carries the sink; it is how
  /// the iPhone screen share's broadcast stats reach the debug log). Android's
  /// plugin has no log sink method.
  static void start() {
    if (_started) return;
    if (!(Platform.isWindows ||
        Platform.isLinux ||
        Platform.isMacOS ||
        Platform.isIOS)) {
      return;
    }
    _started = true;
    FlutterWebRTCEventChannel.instance.handleEvents.stream.listen((data) {
      final map = data['onLogData'];
      if (map is! Map) return;
      final line = '${map['data'] ?? ''}'.trimRight();
      if (line.isEmpty || carriesKey(line)) return;
      network_api
          .logFromDart(message: '[WEBRTC-NATIVE] $line')
          .catchError((_) {});
    });
    // HOLLOW_WEBRTC_LOG=info|verbose widens it for a diagnosis run.
    final severity = Platform.environment['HOLLOW_WEBRTC_LOG'] ?? 'warning';
    const MethodChannel('FlutterWebRTC.Method')
        .invokeMethod<void>('setLogSeverity', {'severity': severity})
        .catchError((_) {});
  }
}
