import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import 'package:webrtc_interface/webrtc_interface.dart';

import 'media_stream_track_impl.dart';
import 'rtc_peerconnection_impl.dart';
import 'rtc_rtp_receiver_impl.dart';
import 'utils.dart';

/// Strategy used by the AVAudioEngine-based audio device module to mute
/// microphone input. iOS/macOS only.
enum MicrophoneMuteMode {
  /// Mute using Voice Processing I/O's input mute. Fast and allows muted
  /// talker detection, but plays the platform's mute/unmute sound effect.
  voiceProcessing,

  /// Mute by restarting the audio engine without microphone input. Slower,
  /// but silent and stops microphone input entirely while muted.
  restartEngine,

  /// Mute by muting the engine's input mixer node. Fast and silent; the
  /// engine and audio session keep running.
  inputMixer,

  /// The mode could not be determined (e.g. unsupported platform).
  unknown,
}

class NativeAudioManagement {
  static Future<void> selectAudioInput(String deviceId) async {
    await WebRTC.invokeMethod(
      'selectAudioInput',
      <String, dynamic>{'deviceId': deviceId},
    );
  }

  static Future<void> setSpeakerphoneOn(bool enable) async {
    await WebRTC.invokeMethod(
      'enableSpeakerphone',
      <String, dynamic>{'enable': enable},
    );
  }

  static Future<void> ensureAudioSession() async {
    await WebRTC.invokeMethod('ensureAudioSession');
  }

  static Future<void> setSpeakerphoneOnButPreferBluetooth() async {
    await WebRTC.invokeMethod('enableSpeakerphoneButPreferBluetooth');
  }

  /// Which output the call is ACTUALLY playing out of right now (Hollow fork
  /// addition, mobile only) — `enumerateDevices()` only reports which outputs
  /// exist, and on both platforms the OS can move the route on its own
  /// (headset hotplug, audioswitch auto-switch), so a route picker cannot
  /// derive the live route from its own last write.
  ///
  /// Android returns an `AudioDeviceKind` type name (`speaker`, `earpiece`,
  /// `wired-headset`, `bluetooth`); iOS returns the `AVAudioSessionPort`
  /// portType of the current route's first output (`Speaker`, `Receiver`,
  /// `Headphones`, `BluetoothHFP`, …). Null when unknown/unsupported.
  static Future<String?> getSelectedAudioOutput() async {
    if (kIsWeb) return null;
    try {
      final res = await WebRTC.invokeMethod('hollowSelectedAudioOutput');
      return res is String && res.isNotEmpty ? res : null;
    } on PlatformException {
      return null;
    } on MissingPluginException {
      return null;
    }
  }

  static Future<void> setVolume(double volume, MediaStreamTrack track) async {
    if (track.kind == 'audio') {
      if (kIsWeb) {
        final constraints = track.getConstraints();
        constraints['volume'] = volume;
        await track.applyConstraints(constraints);
      } else {
        await WebRTC.invokeMethod('setVolume', <String, dynamic>{
          'trackId': track.id,
          'volume': volume,
          'peerConnectionId':
              track is MediaStreamTrackNative ? track.peerConnectionId : null
        });
      }
    }

    return Future.value();
  }

  /// Sets the playback volume of ONE received stream, named by its connection
  /// and receiver (Hollow fork addition). The native side looks only among
  /// that connection's receivers and does nothing when it finds none: a track
  /// id is whatever the sending peer wrote, so it never picks what this
  /// changes (HOL-SEC-190).
  static Future<void> setReceiverVolume(
      double volume, RTCRtpReceiver receiver) async {
    if (receiver.track?.kind != 'audio') return;
    if (kIsWeb) {
      await setVolume(volume, receiver.track!);
      return;
    }
    if (receiver is! RTCRtpReceiverNative) return;
    await WebRTC.invokeMethod('setVolume', <String, dynamic>{
      'peerConnectionId': receiver.peerConnectionId,
      'receiverId': receiver.receiverId,
      'volume': volume,
    });
  }

  /// Sets the playback volume of the audio sections [mids] of
  /// [peerConnection] to 0 and answers once it has landed in the engine
  /// (Hollow fork addition); [setReceiverVolume] answers while its set still
  /// waits in a queue. Reaches a section that has not fired `onTrack`. Throws,
  /// with nothing promised about the volumes, when any of [mids] is missing.
  static Future<void> silenceReceivers(
      RTCPeerConnection peerConnection, Iterable<String> mids) async {
    if (peerConnection is! RTCPeerConnectionNative) {
      throw UnsupportedError('silenceReceivers needs a native connection');
    }
    await WebRTC.invokeMethod('silenceReceivers', <String, dynamic>{
      'peerConnectionId': peerConnection.peerConnectionId,
      'mids': mids.toList(),
    });
  }

  /// The voice chain's settings (Hollow fork addition): one versioned JSON
  /// value (seam 1 of reports/planned/CALL_AUDIO_CHAIN_V2.md) for the
  /// capture post-processor, whose chain (noise suppression, high-pass, EQ,
  /// de-esser, leveler, upward compressor, compressor, limiter) is hollow_core's
  /// Rust implementation. Send it at every capture start (the first one
  /// creates the chain in the background; frames pass through until it is
  /// ready) and on every change. Returns false when Rust could not parse it
  /// (the chain keeps its settings) or no processor exists. Process-global,
  /// live. No-op false on web.
  static Future<bool> setVoiceChain(String json) async {
    if (kIsWeb) return false;
    final ok = await WebRTC.invokeMethod('setVoiceChain', <String, dynamic>{
      'json': json,
    });
    return ok == true;
  }

  /// The manual input threshold in the capture post-processor (Hollow fork
  /// addition, #160): on, the capture leaves as silence until a 2.5 ms block
  /// of it, as it reaches the processor (after the platform's echo canceller,
  /// before the voice chain), rises to [thresholdDb]
  /// dBFS, and closes once a short hold runs out; off, the processor leaves
  /// the audio untouched. Process-global, live. No-op on web.
  static Future<void> setInputGate(bool enabled, double thresholdDb) async {
    if (kIsWeb) return;
    await WebRTC.invokeMethod('setInputGate', <String, dynamic>{
      'enabled': enabled,
      'thresholdDb': thresholdDb,
    });
  }

  /// Record the PROCESSED capture signal (after the voice chain and the
  /// input gate: what a remote peer receives pre-Opus) to a mono 16-bit WAV at
  /// [path] (Hollow fork addition, issue #40 mic test). The capture pipeline
  /// must be LIVE (a PeerConnection carrying the local track) or nothing is
  /// written. Returns true when recording started. No-op false on web.
  static Future<bool> startCaptureRecord(String path) async {
    if (kIsWeb) return false;
    final started =
        await WebRTC.invokeMethod('startCaptureRecord', <String, dynamic>{
      'path': path,
    });
    return started == true;
  }

  /// Stop the capture recording started by [startCaptureRecord] and finalize
  /// the WAV file. Safe to call when not recording. No-op on web.
  static Future<void> stopCaptureRecord() async {
    if (kIsWeb) return;
    await WebRTC.invokeMethod('stopCaptureRecord');
  }

  /// Offline-render a RAW mono 16-bit PCM WAV through a FRESH instance of
  /// the native capture processor (the same voice chain live calls run, set
  /// to [json]; the input gate when [inputGate]) and write the processed WAV
  /// to [outPath] (Hollow fork addition, issue #40 mic test). No live WebRTC
  /// session involved. A chain that could not start or run is a
  /// PlatformException with the reason, never the raw take. Windows, Linux,
  /// macOS and iOS; Android fails with MissingPluginException. No-op false on
  /// web.
  static Future<bool> renderVoiceWav({
    required String inPath,
    required String outPath,
    required String json,
    bool inputGate = false,
    double inputGateDb = -50.0,
  }) async {
    if (kIsWeb) return false;
    final ok = await WebRTC.invokeMethod('hollowRenderVoiceWav', {
      'inPath': inPath,
      'outPath': outPath,
      'json': json,
      'inputGate': inputGate,
      'inputGateDb': inputGateDb,
    });
    return ok == true;
  }

  /// Tell the capture post-processor whether the mic is MUTED (Hollow fork
  /// addition). The APM keeps processing real mic input while the outbound
  /// track is disabled, so without this the chain's leveler adapts to
  /// whatever the room plays while muted (e.g. shared music on speakers) and
  /// the voice comes back buried on unmute. Process-global, live. No-op on
  /// web.
  static Future<void> setCaptureMuted(bool muted) async {
    if (kIsWeb) return;
    await WebRTC.invokeMethod('setCaptureMuted', <String, dynamic>{
      'muted': muted,
    });
  }

  /// Tell the capture post-processor that screen-share AUDIO is active on
  /// this device — either sending a share with audio or playing a received
  /// one (Hollow fork addition). Holds the chain's adaptation for the whole
  /// share: continuous speaker/room music bleed would otherwise re-calibrate
  /// the leveler to the music, burying the voice. Process-global, live.
  /// No-op on web.
  static Future<void> setCaptureServoHold(bool hold) async {
    if (kIsWeb) return;
    await WebRTC.invokeMethod('setCaptureServoHold', <String, dynamic>{
      'hold': hold,
    });
  }

  /// Live microphone readouts from the capture post-processor (Hollow fork
  /// addition): the source for speaking indicators, the threshold bar and
  /// the call delay meter. Polled several times a second during a call.
  ///
  /// - `levelDb` (double): decaying peak-hold of the capture RMS as it
  ///   reaches the processor (before the chain), dBFS; -100 = silence.
  /// - `vad` (double): the chain's voice probability 0..1, -1 without one.
  /// - `gateOpen` / `inputDb` (#160): whether the input gate passed the last
  ///   frame (true while off) and the level it judges (-100 while off).
  /// - `voice` (a `Map<String, dynamic>`): `state` (loading, ready, failed,
  ///   unavailable, bypassed), `engine` (dpdfnet, rnnoise, off), `fallback`
  ///   (none, narrowband, slow, error, few_cores), `frames` (> 0 is THE proof the chain
  ///   ran) and, only while a chain runs, `nsMs`, `nsMsP99`, `vad`,
  ///   `inputDb`, `outputDb`, `levelerDb`, `upwardDb`, `compGrDb`,
  ///   `limiterGrDb`, `deessGrDb`, `delayMs` (a missing `delayMs` means
  ///   unknown), plus `rc` (the last process return code).
  /// - `rate`, `bufferSize`, `chainEmaMs`, `captureGaps`, `worstGapMs`: the
  ///   stream shape and the capture sentinels.
  ///
  /// getStats is no source for the LOCAL level: desktop reports no outgoing
  /// level at all. Process-global, works with no peer connected. Returns an
  /// empty map on web/unsupported.
  static Future<Map<String, dynamic>> getCaptureLevel() async {
    if (kIsWeb) return const {};
    try {
      final res = await WebRTC.invokeMethod('getCaptureLevel');
      if (res is Map) {
        return res.map((k, v) => MapEntry(
            k.toString(),
            v is Map ? v.map((k2, v2) => MapEntry(k2.toString(), v2)) : v));
      }
      return const {};
    } on PlatformException {
      return const {};
    } on MissingPluginException {
      return const {};
    }
  }

  /// Begin out-of-process rendering of the given received voices (Hollow
  /// fork, Windows only), each at its wanted [volume], so they play from a
  /// child process the entire-screen share capture excludes. Incremental: a
  /// voice already redirected only takes the new volume.
  ///
  /// Each voice is named by its connection and receiver, never by its track
  /// id: the sender writes that id (HOL-SEC-191). Returns the child's process
  /// id, or 0 when nothing is redirected or the platform has no redirect.
  static Future<int> voiceRedirectStart(
      List<({RTCRtpReceiver receiver, double volume})> voices) async {
    if (kIsWeb) return 0;
    final named = [
      for (final v in voices)
        if (v.receiver is RTCRtpReceiverNative &&
            v.receiver.track?.kind == 'audio')
          <String, dynamic>{
            'peerConnectionId':
                (v.receiver as RTCRtpReceiverNative).peerConnectionId,
            'receiverId': v.receiver.receiverId,
            'volume': v.volume,
          },
    ];
    if (named.isEmpty) return 0;
    try {
      final res = await WebRTC.invokeMethod(
          'voiceRedirectStart', <String, dynamic>{'receivers': named});
      if (res is Map) {
        final pid = res['pid'];
        if (pid is int) return pid;
        if (pid is num) return pid.toInt();
      }
      return 0;
    } on PlatformException {
      return 0;
    } on MissingPluginException {
      return 0;
    }
  }

  /// Stop the out-of-process voice redirect started by [voiceRedirectStart]:
  /// each voice plays in-process again at its last wanted volume, and the
  /// child shuts down. No-op on web / non-Windows.
  static Future<void> voiceRedirectStop() async {
    if (kIsWeb) return;
    try {
      await WebRTC.invokeMethod('voiceRedirectStop');
    } on PlatformException {
      // best-effort
    } on MissingPluginException {
      // best-effort
    }
  }

  /// Start a native PCM player for received screen-share audio (Hollow fork,
  /// mobile). Plays raw 48 kHz stereo int16 PCM on the MEDIA output path —
  /// deliberately OUTSIDE the WebRTC voice session, so the call's AEC/AGC/
  /// speech processing can't mangle the shared music. Desktop uses an
  /// out-of-process renderer exe instead; this is the Android/iOS sibling.
  /// No-op on web.
  static Future<void> startScreenAudioPlayer() async {
    if (kIsWeb) return;
    await WebRTC.invokeMethod('startScreenAudioPlayer');
  }

  /// Feed one decoded PCM buffer (interleaved 48 kHz stereo signed-16-bit LE)
  /// to the native screen-audio player started by [startScreenAudioPlayer].
  /// No-op on web. Safe to call before start (dropped natively).
  static Future<void> writeScreenAudioPcm(Uint8List pcm) async {
    if (kIsWeb) return;
    await WebRTC.invokeMethod('writeScreenAudioPcm', <String, dynamic>{
      'pcm': pcm,
    });
  }

  /// Stop and release the native screen-audio player. No-op on web.
  static Future<void> stopScreenAudioPlayer() async {
    if (kIsWeb) return;
    await WebRTC.invokeMethod('stopScreenAudioPlayer');
  }

  static Future<void> setMicrophoneMute(
      bool mute, MediaStreamTrack track) async {
    if (track.kind != 'audio') {
      throw 'The is not an audio track => $track';
    }

    if (!kIsWeb) {
      try {
        await WebRTC.invokeMethod(
          'setMicrophoneMute',
          <String, dynamic>{'trackId': track.id, 'mute': mute},
        );
      } on PlatformException catch (e) {
        throw 'Unable to MediaStreamTrack::setMicrophoneMute: ${e.message}';
      }
    }
    track.enabled = !mute;
  }

  // ADM APIs
  static Future<void> startLocalRecording() async {
    if (!kIsWeb) {
      try {
        await WebRTC.invokeMethod(
          'startLocalRecording',
          <String, dynamic>{},
        );
      } on PlatformException catch (e) {
        throw 'Unable to start local recording: ${e.message}';
      }
    }
  }

  static Future<void> stopLocalRecording() async {
    if (!kIsWeb) {
      try {
        await WebRTC.invokeMethod(
          'stopLocalRecording',
          <String, dynamic>{},
        );
      } on PlatformException catch (e) {
        throw 'Unable to stop local recording: ${e.message}';
      }
    }
  }

  static Future<bool> isVoiceProcessingEnabled() async {
    if (kIsWeb) return false;

    try {
      final result = await WebRTC.invokeMethod(
        'isVoiceProcessingEnabled',
        <String, dynamic>{},
      );
      return result as bool;
    } on PlatformException catch (e) {
      throw 'Unable to get isVoiceProcessingEnabled: ${e.message}';
    }
  }

  static Future<bool> isVoiceProcessingBypassed() async {
    if (kIsWeb) return false;

    try {
      final result = await WebRTC.invokeMethod(
        'isVoiceProcessingBypassed',
        <String, dynamic>{},
      );
      return result as bool;
    } on PlatformException catch (e) {
      throw 'Unable to get isVoiceProcessingBypassed: ${e.message}';
    }
  }

  static Future<void> setIsVoiceProcessingBypassed(bool value) async {
    if (kIsWeb) return;

    try {
      await WebRTC.invokeMethod(
        'setIsVoiceProcessingBypassed',
        <String, dynamic>{"value": value},
      );
    } on PlatformException catch (e) {
      throw 'Unable to set isVoiceProcessingBypassed: ${e.message}';
    }
  }

  static bool get _supportsMicrophoneMuteMode =>
      !kIsWeb && (WebRTC.platformIsIOS || WebRTC.platformIsMacOS);

  static bool get _supportsAdmMicrophoneMute =>
      !kIsWeb &&
      (WebRTC.platformIsIOS ||
          WebRTC.platformIsMacOS ||
          WebRTC.platformIsAndroid);

  /// Returns the current microphone mute mode of the audio device module.
  ///
  /// iOS/macOS only. On all other platforms (Android, web, desktop) this
  /// returns [MicrophoneMuteMode.unknown] without calling into native code,
  /// so it is always safe to call from cross-platform code.
  static Future<MicrophoneMuteMode> getMicrophoneMuteMode() async {
    if (!_supportsMicrophoneMuteMode) {
      return MicrophoneMuteMode.unknown;
    }

    try {
      final result = await WebRTC.invokeMethod(
        'getMicrophoneMuteMode',
        <String, dynamic>{},
      );
      return MicrophoneMuteMode.values.firstWhere(
        (mode) => mode.name == result,
        orElse: () => MicrophoneMuteMode.unknown,
      );
    } on PlatformException catch (e) {
      throw 'Unable to get microphoneMuteMode: ${e.message}';
    }
  }

  /// Sets how the audio device module mutes microphone input.
  ///
  /// iOS/macOS only. On all other platforms (Android, web, desktop) this is
  /// a no-op that completes normally, so it is always safe to call from
  /// cross-platform code. Passing [MicrophoneMuteMode.unknown] (the value
  /// [getMicrophoneMuteMode] reports on unsupported platforms) is also a
  /// no-op, so `set(await get())` round-trips safely everywhere.
  static Future<void> setMicrophoneMuteMode(MicrophoneMuteMode mode) async {
    if (mode == MicrophoneMuteMode.unknown) return;

    if (!_supportsMicrophoneMuteMode) return;

    try {
      await WebRTC.invokeMethod(
        'setMicrophoneMuteMode',
        <String, dynamic>{'mode': mode.name},
      );
    } on PlatformException catch (e) {
      throw 'Unable to set microphoneMuteMode: ${e.message}';
    }
  }

  /// Returns whether microphone input is muted at the audio device module
  /// level. Unrelated to `MediaStreamTrack.enabled`.
  ///
  /// Supported on iOS/macOS and Android; on all other platforms this returns
  /// `false` without calling into native code.
  static Future<bool> isMicrophoneMuted() async {
    if (!_supportsAdmMicrophoneMute) return false;

    try {
      final result = await WebRTC.invokeMethod(
        'isMicrophoneMuted',
        <String, dynamic>{},
      );
      return result as bool;
    } on PlatformException catch (e) {
      throw 'Unable to get isMicrophoneMuted: ${e.message}';
    }
  }

  /// Mutes or unmutes microphone input at the audio device module level.
  /// Unrelated to `MediaStreamTrack.enabled`.
  ///
  /// Supported on iOS/macOS (where the muting strategy is controlled by
  /// [setMicrophoneMuteMode]) and Android; on all other platforms this is a
  /// no-op that completes normally.
  static Future<void> setMicrophoneMuted(bool muted) async {
    if (!_supportsAdmMicrophoneMute) return;

    try {
      await WebRTC.invokeMethod(
        'setMicrophoneMuted',
        <String, dynamic>{'muted': muted},
      );
    } on PlatformException catch (e) {
      throw 'Unable to set isMicrophoneMuted: ${e.message}';
    }
  }
}
