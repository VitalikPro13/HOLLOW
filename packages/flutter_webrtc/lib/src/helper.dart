import 'dart:math';

import 'package:flutter/foundation.dart';

import 'package:logger/logger.dart';

import '../flutter_webrtc.dart';
import 'native_logs_listener.dart';

class Helper {
  /// Set Logger object for webrtc;
  ///
  /// Params:
  ///
  /// "severity": possible values: ['verbose', 'info', 'warning', 'error', 'none']
  static void setLogger(Logger logger, [String severity = 'none']) {
    NativeLogsListener.instance.setLogger(logger, severity);
  }

  static Future<List<MediaDeviceInfo>> enumerateDevices(String type) async {
    var devices = await navigator.mediaDevices.enumerateDevices();
    return devices.where((d) => d.kind == type).toList();
  }

  /// Return the available cameras
  ///
  /// Note: Make sure to call this gettet after
  /// navigator.mediaDevices.getUserMedia(), otherwise the devices will not be
  /// listed.
  static Future<List<MediaDeviceInfo>> get cameras =>
      enumerateDevices('videoinput');

  /// Return the available audiooutputs
  ///
  /// Note: Make sure to call this gettet after
  /// navigator.mediaDevices.getUserMedia(), otherwise the devices will not be
  /// listed.
  static Future<List<MediaDeviceInfo>> get audiooutputs =>
      enumerateDevices('audiooutput');

  /// For web implementation, make sure to pass the target deviceId
  static Future<bool> switchCamera(MediaStreamTrack track,
      [String? deviceId, MediaStream? stream]) async {
    if (track.kind != 'video') {
      throw 'The is not a video track => $track';
    }

    if (!kIsWeb) {
      return WebRTC.invokeMethod(
        'mediaStreamTrackSwitchCamera',
        <String, dynamic>{'trackId': track.id},
      ).then((value) => value ?? false);
    }

    if (deviceId == null) throw 'You need to specify the deviceId';
    if (stream == null) throw 'You need to specify the stream';

    var cams = await cameras;
    if (!cams.any((e) => e.deviceId == deviceId)) {
      throw 'The provided deviceId is not available, make sure to retreive the deviceId from Helper.cammeras()';
    }

    // stop only video tracks
    // so that we can recapture video track
    stream.getVideoTracks().forEach((track) {
      track.stop();
      stream.removeTrack(track);
    });

    var mediaConstraints = {
      'audio': false, // NO need to capture audio again
      'video': {'deviceId': deviceId}
    };

    var newStream = await openCamera(mediaConstraints);
    var newCamTrack = newStream.getVideoTracks()[0];

    await stream.addTrack(newCamTrack, addToNative: true);

    return Future.value(true);
  }

  static Future<void> setZoom(MediaStreamTrack videoTrack, double zoomLevel) =>
      CameraUtils.setZoom(videoTrack, zoomLevel);

  static Future<void> setFocusMode(
          MediaStreamTrack videoTrack, CameraFocusMode focusMode) =>
      CameraUtils.setFocusMode(videoTrack, focusMode);

  static Future<void> setFocusPoint(
          MediaStreamTrack videoTrack, Point<double>? point) =>
      CameraUtils.setFocusPoint(videoTrack, point);

  static Future<void> setExposureMode(
          MediaStreamTrack videoTrack, CameraExposureMode exposureMode) =>
      CameraUtils.setExposureMode(videoTrack, exposureMode);

  static Future<void> setExposurePoint(
          MediaStreamTrack videoTrack, Point<double>? point) =>
      CameraUtils.setExposurePoint(videoTrack, point);

  /// Used to select a specific audio output device.
  ///
  /// Note: This method is only used for Flutter native,
  /// supported on iOS/Android/macOS/Windows.
  ///
  /// Android/macOS/Windows: Can be used to switch all output devices.
  /// iOS: you can only switch directly between the
  /// speaker and the preferred device
  /// web: flutter web can use RTCVideoRenderer.audioOutput instead
  static Future<void> selectAudioOutput(String deviceId) async {
    await navigator.mediaDevices
        .selectAudioOutput(AudioOutputOptions(deviceId: deviceId));
  }

  /// Set audio input device for Flutter native
  /// Note: The usual practice in flutter web is to use deviceId as the
  /// `getUserMedia` parameter to get a new audio track and replace it with the
  ///  audio track in the original rtpsender.
  static Future<void> selectAudioInput(String deviceId) =>
      NativeAudioManagement.selectAudioInput(deviceId);

  /// Set the W3C contentHint on a native video track ('' | 'motion' |
  /// 'detail' | 'text'). 'detail'/'text' force the screencast encoding
  /// pipeline for the track's sender, 'motion' forces the camera pipeline,
  /// '' defers to the capture source's is_screencast flag.
  ///
  /// Hollow desktop (Windows/Linux) only — rides the patched libwebrtc
  /// wrapper's RTCVideoTrack::SetContentHint; other platforms have no
  /// handler and will throw [PlatformException].
  static Future<void> setVideoContentHint(
      MediaStreamTrack track, String hint) async {
    await WebRTC.invokeMethod('videoTrackSetContentHint', <String, dynamic>{
      'trackId': track.id,
      'hint': hint,
    });
  }

  /// Enable or disable speakerphone
  /// for iOS/Android only
  static Future<void> setSpeakerphoneOn(bool enable) =>
      NativeAudioManagement.setSpeakerphoneOn(enable);

  /// Ensure audio session
  /// for iOS only
  static Future<void> ensureAudioSession() =>
      NativeAudioManagement.ensureAudioSession();

  /// Enable speakerphone, but use bluetooth if audio output device available
  /// for iOS/Android only
  static Future<void> setSpeakerphoneOnButPreferBluetooth() =>
      NativeAudioManagement.setSpeakerphoneOnButPreferBluetooth();

  /// The output the call is ACTUALLY on right now (Hollow fork, mobile only).
  /// Android: an AudioDeviceKind type name. iOS: an AVAudioSessionPort
  /// portType. Null when unknown. See [NativeAudioManagement.getSelectedAudioOutput].
  static Future<String?> getSelectedAudioOutput() =>
      NativeAudioManagement.getSelectedAudioOutput();

  /// To select a a specific camera, you need to set constraints
  /// eg.
  /// var constraints = {
  ///      'audio': true,
  ///      'video': {
  ///          'deviceId': Helper.cameras[0].deviceId,
  ///          }
  ///      };
  ///
  /// var stream = await Helper.openCamera(constraints);
  ///
  static Future<MediaStream> openCamera(Map<String, dynamic> mediaConstraints) {
    return navigator.mediaDevices.getUserMedia(mediaConstraints);
  }

  /// Set the volume for Flutter native
  static Future<void> setVolume(double volume, MediaStreamTrack track) =>
      NativeAudioManagement.setVolume(volume, track);

  /// Sets the playback volume of one received stream by its connection and
  /// receiver (Hollow fork addition); see
  /// [NativeAudioManagement.setReceiverVolume].
  static Future<void> setReceiverVolume(
          double volume, RTCRtpReceiver receiver) =>
      NativeAudioManagement.setReceiverVolume(volume, receiver);

  /// The voice chain's settings JSON (Hollow fork addition); see
  /// [NativeAudioManagement.setVoiceChain]. Send at every capture start and
  /// on every change. False when Rust could not parse it. Process-global,
  /// live. No-op false on web.
  static Future<bool> setVoiceChain(String json) =>
      NativeAudioManagement.setVoiceChain(json);

  /// Tell the capture post-processor whether the mic is muted (Hollow fork
  /// addition) so the chain's leveler FREEZES instead of adapting to
  /// non-call audio (room music bleed) while the outbound track is disabled.
  /// Process-global, live. No-op on web.
  static Future<void> setCaptureMuted(bool muted) =>
      NativeAudioManagement.setCaptureMuted(muted);

  /// The manual input threshold (Hollow fork addition, #160); see
  /// [NativeAudioManagement.setInputGate]. Process-global, live.
  static Future<void> setInputGate(bool enabled, double thresholdDb) =>
      NativeAudioManagement.setInputGate(enabled, thresholdDb);

  /// Record the PROCESSED capture signal (after the voice chain and the
  /// input gate: what a remote peer hears pre-Opus) to a mono 16-bit WAV (Hollow fork
  /// addition, issue #40 mic test). Requires a live capture pipeline (a PC
  /// carrying the local track). Returns true when recording started.
  static Future<bool> startCaptureRecord(String path) =>
      NativeAudioManagement.startCaptureRecord(path);

  /// Stop and finalize the [startCaptureRecord] WAV. Safe when idle.
  static Future<void> stopCaptureRecord() =>
      NativeAudioManagement.stopCaptureRecord();

  /// Offline-render a raw mono 16-bit WAV through a fresh instance of the
  /// native capture processor with the chain set to [json] (Hollow fork
  /// addition, issue #40 mic test; not on Android). Returns true when the
  /// processed WAV was written.
  static Future<bool> renderVoiceWav({
    required String inPath,
    required String outPath,
    required String json,
    bool inputGate = false,
    double inputGateDb = -50.0,
  }) =>
      NativeAudioManagement.renderVoiceWav(
        inPath: inPath,
        outPath: outPath,
        json: json,
        inputGate: inputGate,
        inputGateDb: inputGateDb,
      );

  /// Tell the capture post-processor that screen-share audio is active on
  /// this device (sending or playing): the chain's adaptation holds for the
  /// whole share so continuous music bleed can't re-calibrate the leveler.
  /// Process-global, live. No-op on web.
  static Future<void> setCaptureServoHold(bool hold) =>
      NativeAudioManagement.setCaptureServoHold(hold);

  /// Live microphone readouts (Hollow fork addition): `levelDb`, `vad`,
  /// `gateOpen`, `inputDb`, the chain's `voice` map (state, engine,
  /// fallback, frames, delayMs and its stage readouts) and the capture
  /// sentinels; see [NativeAudioManagement.getCaptureLevel]. Empty map on
  /// web.
  static Future<Map<String, dynamic>> getCaptureLevel() =>
      NativeAudioManagement.getCaptureLevel();

  /// Start a native PCM player for received screen-share audio (Hollow fork,
  /// mobile). Plays 48 kHz stereo int16 PCM on the media output path, OUTSIDE
  /// the WebRTC voice session so the call's AEC/AGC can't mangle the shared
  /// music. Desktop uses an out-of-process renderer exe instead.
  static Future<void> startScreenAudioPlayer() =>
      NativeAudioManagement.startScreenAudioPlayer();

  /// Feed one decoded PCM buffer (interleaved 48 kHz stereo s16le) to the
  /// native screen-audio player.
  static Future<void> writeScreenAudioPcm(Uint8List pcm) =>
      NativeAudioManagement.writeScreenAudioPcm(pcm);

  /// Stop and release the native screen-audio player.
  static Future<void> stopScreenAudioPlayer() =>
      NativeAudioManagement.stopScreenAudioPlayer();

  /// Begin out-of-process rendering of received voices, each named by its
  /// connection and receiver and played at its wanted volume (Hollow fork,
  /// Windows only); see [NativeAudioManagement.voiceRedirectStart].
  static Future<int> voiceRedirectStart(
          List<({RTCRtpReceiver receiver, double volume})> voices) =>
      NativeAudioManagement.voiceRedirectStart(voices);

  /// Stop the out-of-process voice redirect: restores in-process playout and
  /// shuts the renderer child down.
  static Future<void> voiceRedirectStop() =>
      NativeAudioManagement.voiceRedirectStop();

  /// Set the microphone mute/unmute for Flutter native
  static Future<void> setMicrophoneMute(bool mute, MediaStreamTrack track) =>
      NativeAudioManagement.setMicrophoneMute(mute, track);

  /// Set the audio configuration to for Android.
  /// Must be set before initiating a WebRTC session and cannot be changed
  /// mid session.
  static Future<void> setAndroidAudioConfiguration(
          AndroidAudioConfiguration androidAudioConfiguration) =>
      AndroidNativeAudioManagement.setAndroidAudioConfiguration(
          androidAudioConfiguration);

  /// After Android app finishes a session, on audio focus loss, clear the active communication device.
  static Future<void> clearAndroidCommunicationDevice() =>
      WebRTC.invokeMethod('clearAndroidCommunicationDevice');

  /// Hollow fork (#154, Android only): keeps call audio (the audio mode and
  /// the microphone foreground service) up under [key] until
  /// [releaseCallAudioKey], whatever tracks and connections come and go.
  static Future<void> holdCallAudioKey(String key) =>
      WebRTC.invokeMethod('holdCallAudioKey', <String, dynamic>{'key': key});

  /// Hollow fork (#154, Android only): the end of [holdCallAudioKey].
  static Future<void> releaseCallAudioKey(String key) =>
      WebRTC.invokeMethod('releaseCallAudioKey', <String, dynamic>{'key': key});

  /// Set the audio configuration for iOS
  static Future<void> setAppleAudioConfiguration(
          AppleAudioConfiguration appleAudioConfiguration) =>
      AppleNativeAudioManagement.setAppleAudioConfiguration(
          appleAudioConfiguration);

  /// Set the audio configuration for iOS
  static Future<void> setAppleAudioIOMode(AppleAudioIOMode mode,
          {bool preferSpeakerOutput = false}) =>
      AppleNativeAudioManagement.setAppleAudioConfiguration(
          AppleNativeAudioManagement.getAppleAudioConfigurationForMode(mode,
              preferSpeakerOutput: preferSpeakerOutput));

  /// Request capture permission for Android/macOS.
  ///
  /// When [fullScreenOnly] is true and running on Android 14+ (API 34), the
  /// MediaProjection consent dialog only offers entire-screen capture and the
  /// single-app option is removed (via
  /// `MediaProjectionConfig.createConfigForDefaultDisplay()`). Has no effect on
  /// older Android versions or on macOS. Defaults to false, which keeps the
  /// platform's default user-choice dialog.
  static Future<bool> requestCapturePermission(
      {bool fullScreenOnly = false}) async {
    if (WebRTC.platformIsAndroid || WebRTC.platformIsMacOS) {
      return await WebRTC.invokeMethod(
        'requestCapturePermission',
        <String, dynamic>{'fullScreenOnly': fullScreenOnly},
      );
    } else {
      throw Exception(
          'requestCapturePermission only support for Android/macOS');
    }
  }
}
