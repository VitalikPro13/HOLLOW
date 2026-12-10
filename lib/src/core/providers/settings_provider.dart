import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/services/input_gate.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/reduce_motion.dart';
import 'package:hollow/src/core/voice_note_name.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

/// The predicate moved to core so a pure preview can read it; re-exported
/// here because every existing caller imports this file for it.
export 'package:hollow/src/core/voice_note_name.dart'
    show isVoiceMessageFile;

/// Whether closing the window minimizes to the tray instead of quitting. Default true.
final minimizeToTrayProvider =
    AsyncNotifierProvider<MinimizeToTrayNotifier, bool>(
        MinimizeToTrayNotifier.new);

class MinimizeToTrayNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async {
    final val = await storage_api.loadSetting(key: 'minimize_to_tray');
    return val != 'false'; // Default true.
  }

  Future<void> setEnabled(bool value) async {
    await storage_api.saveSetting(
      key: 'minimize_to_tray',
      value: value.toString(),
    );
    state = AsyncData(value);
  }
}

/// Reduce-motion preference: Auto (default, follow the OS flag), On, or Off.
///
/// Effective reduce-motion (OS flag OR override) is owned by
/// [ReduceMotionController]; this provider persists the choice and pushes it
/// there. The legacy `disable_animations` bool migrates on first read.
final reduceMotionProvider =
    AsyncNotifierProvider<ReduceMotionNotifier, ReduceMotionMode>(
        ReduceMotionNotifier.new);

class ReduceMotionNotifier extends AsyncNotifier<ReduceMotionMode> {
  @override
  Future<ReduceMotionMode> build() async {
    final raw = await storage_api.loadSetting(key: 'reduce_motion_mode');
    if (raw != null && raw.isNotEmpty) {
      final mode = ReduceMotionMode.fromKey(raw);
      ReduceMotionController.instance.setMode(mode);
      return mode;
    }
    // Migrate the legacy disable_animations bool.
    final legacy = await storage_api.loadSetting(key: 'disable_animations');
    final migrated =
        legacy == 'true' ? ReduceMotionMode.on : ReduceMotionMode.auto;
    await storage_api.saveSetting(
      key: 'reduce_motion_mode',
      value: migrated.key,
    );
    ReduceMotionController.instance.setMode(migrated);
    return migrated;
  }

  Future<void> setMode(ReduceMotionMode mode) async {
    await storage_api.saveSetting(
      key: 'reduce_motion_mode',
      value: mode.key,
    );
    ReduceMotionController.instance.setMode(mode);
    state = AsyncData(mode);
  }
}

/// Whether to reduce transparency / blur effects (accessibility).
///
/// The background-image panel renders fully opaque. Persisted as `reduce_transparency`. Default: false.
final reduceTransparencyProvider =
    AsyncNotifierProvider<ReduceTransparencyNotifier, bool>(
        ReduceTransparencyNotifier.new);

class ReduceTransparencyNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async {
    final val = await storage_api.loadSetting(key: 'reduce_transparency');
    return val == 'true';
  }

  Future<void> setEnabled(bool value) async {
    await storage_api.saveSetting(
      key: 'reduce_transparency',
      value: value.toString(),
    );
    state = AsyncData(value);
  }
}

/// The slow animated blobs behind the chat and the home screen. Off by
/// default: the flat canvas is the design, the motion an opt-in. Persisted as
/// `ambient_background`.
final ambientBackgroundProvider =
    AsyncNotifierProvider<AmbientBackgroundNotifier, bool>(
        AmbientBackgroundNotifier.new);

class AmbientBackgroundNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async {
    final val = await storage_api.loadSetting(key: 'ambient_background');
    return val == 'true';
  }

  Future<void> setEnabled(bool value) async {
    state = AsyncData(value);
    await storage_api.saveSetting(
      key: 'ambient_background',
      value: value.toString(),
    );
  }
}

/// Preferred audio input device ID. Null/empty = system default.
final audioInputDeviceProvider =
    AsyncNotifierProvider<AudioInputDeviceNotifier, String?>(
        AudioInputDeviceNotifier.new);

class AudioInputDeviceNotifier extends AsyncNotifier<String?> {
  @override
  Future<String?> build() async {
    final val = await storage_api.loadSetting(key: 'audio_input_device');
    return (val == null || val.isEmpty) ? null : val;
  }

  Future<void> setDevice(String? deviceId) async {
    await storage_api.saveSetting(
      key: 'audio_input_device',
      value: deviceId ?? '',
    );
    state = AsyncData(deviceId);
  }
}

/// Preferred audio output device ID. Null/empty = system default.
final audioOutputDeviceProvider =
    AsyncNotifierProvider<AudioOutputDeviceNotifier, String?>(
        AudioOutputDeviceNotifier.new);

class AudioOutputDeviceNotifier extends AsyncNotifier<String?> {
  @override
  Future<String?> build() async {
    final val = await storage_api.loadSetting(key: 'audio_output_device');
    return (val == null || val.isEmpty) ? null : val;
  }

  Future<void> setDevice(String? deviceId) async {
    await storage_api.saveSetting(
      key: 'audio_output_device',
      value: deviceId ?? '',
    );
    state = AsyncData(deviceId);
  }
}

/// Preferred camera device ID. Null/empty = system default.
final cameraDeviceProvider =
    AsyncNotifierProvider<CameraDeviceNotifier, String?>(
        CameraDeviceNotifier.new);

class CameraDeviceNotifier extends AsyncNotifier<String?> {
  @override
  Future<String?> build() async {
    final val = await storage_api.loadSetting(key: 'camera_device');
    return (val == null || val.isEmpty) ? null : val;
  }

  Future<void> setDevice(String? deviceId) async {
    await storage_api.saveSetting(
      key: 'camera_device',
      value: deviceId ?? '',
    );
    state = AsyncData(deviceId);
  }
}

/// Outgoing image quality tier, driving the Rust WebP encoder. Persisted as
/// `image_quality`. Default: balanced.
///
/// Lossless is only worth picking for pixel art, diagrams or tiny text; for
/// photos Balanced is indistinguishable at render sizes and ~95% smaller.
enum ImageQuality {
  lossless('Lossless (100%)', 'Pixel-perfect: for art, diagrams, screenshots'),
  balanced('Balanced (50%)', 'Indistinguishable, ~95% smaller'),
  small('Small (30%)', 'Aggressive compression for slow connections');

  final String label;
  final String description;
  const ImageQuality(this.label, this.description);
}

final imageQualityProvider =
    AsyncNotifierProvider<ImageQualityNotifier, ImageQuality>(
        ImageQualityNotifier.new);

class ImageQualityNotifier extends AsyncNotifier<ImageQuality> {
  @override
  Future<ImageQuality> build() async {
    final val = await storage_api.loadSetting(key: 'image_quality');
    return ImageQuality.values.firstWhere(
      (q) => q.name == val,
      orElse: () => ImageQuality.balanced,
    );
  }

  Future<void> setQuality(ImageQuality quality) async {
    await storage_api.saveSetting(
      key: 'image_quality',
      value: quality.name,
    );
    state = AsyncData(quality);
  }
}

/// Audio quality preset for voice calls.
/// Controls Opus bitrate and stereo settings via SDP munging.
enum AudioQualityPreset {
  voice('Voice', 96000, false),     // 96 kbps mono — high-quality speech
  music('Music', 128000, true),     // 128 kbps stereo — CD-like quality
  hifi('Hi-Fi', 256000, true);      // 256 kbps stereo — perceptually lossless

  final String label;
  final int bitrate;    // bits per second
  final bool stereo;
  const AudioQualityPreset(this.label, this.bitrate, this.stereo);
}

final audioQualityProvider =
    AsyncNotifierProvider<AudioQualityNotifier, AudioQualityPreset>(
        AudioQualityNotifier.new);

class AudioQualityNotifier extends AsyncNotifier<AudioQualityPreset> {
  @override
  Future<AudioQualityPreset> build() async {
    final val = await storage_api.loadSetting(key: 'audio_quality');
    return AudioQualityPreset.values.firstWhere(
      (p) => p.name == val,
      orElse: () => AudioQualityPreset.voice,
    );
  }

  Future<void> setPreset(AudioQualityPreset preset) async {
    await storage_api.saveSetting(
      key: 'audio_quality',
      value: preset.name,
    );
    state = AsyncData(preset);
  }
}

/// Microphone input gain, the LINEAR multiplier applied post-APM by the
/// native capture processor. With voice enhancement ON it is the chain's input
/// trim (2.0x = "100%"); with it OFF, the legacy flat makeup gain. Ignored
/// while Dynamic mode auto-levels. See [kMicGainDisplayUnit] for the % mapping.
final micGainProvider =
    AsyncNotifierProvider<MicGainNotifier, double>(MicGainNotifier.new);

/// Mic gain bounds (linear multiplier). The slider goes both ways around the
/// default: down to 34% (0.68x, a non-zero floor so it can't mute the mic) and
/// up to 200% (4.0x, where the limiter still prevents clipping).
const double kMicGainMin = 0.68;
const double kMicGainMax = 4.0;

/// The gain the UI shows as "100%". Display % = round(gain /
/// kMicGainDisplayUnit * 100), so 0.68x→34%, 2.0x→100%, 4.0x→200%.
const double kMicGainDisplayUnit = 2.0;

/// Default gain: 50% (0.5x trim into the enhancement chain). Unity trim
/// overdrives the chain on decent mics, and a good hot mic wanted 34%.
/// Dynamic mode, the default, ignores this and auto-levels instead.
const double kMicGainDefault = 1.0;

class MicGainNotifier extends AsyncNotifier<double> {
  @override
  Future<double> build() async {
    // v2 key: the rescale changed both the range and the meaning, so reading the
    // old 'mic_gain' key would pin pre-rescale users at its old clamp floor.
    // Everyone restarts at the 100% default instead.
    final val = await storage_api.loadSetting(key: 'mic_gain_v2');
    if (val == null || val.isEmpty) return kMicGainDefault;
    return (double.tryParse(val) ?? kMicGainDefault)
        .clamp(kMicGainMin, kMicGainMax);
  }

  Future<void> setGain(double gain) async {
    final clamped = gain.clamp(kMicGainMin, kMicGainMax);
    await storage_api.saveSetting(
      key: 'mic_gain_v2',
      value: clamped.toStringAsFixed(2),
    );
    state = AsyncData(clamped);
  }
}

/// The manual input threshold (#160): off by default, so a mic that never
/// met the setting sends everything it hears, as before.
final inputThresholdEnabledProvider =
    AsyncNotifierProvider<InputThresholdEnabledNotifier, bool>(
        InputThresholdEnabledNotifier.new);

/// The input threshold's line, in dBFS of the raw mic level.
final inputThresholdDbProvider =
    AsyncNotifierProvider<InputThresholdDbNotifier, double>(
        InputThresholdDbNotifier.new);

/// Threshold bounds and default (dBFS). The default sits where the speaking
/// indicator's own floor has always been: above room tone, below speech.
const double kInputThresholdMinDb = -70.0;
const double kInputThresholdMaxDb = -10.0;
const double kInputThresholdDefaultDb = -45.0;

class InputThresholdEnabledNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async {
    final val = await storage_api.loadSetting(key: 'input_threshold');
    final on = val == 'true';
    InputGate.update(enabled: on);
    return on;
  }

  Future<void> setEnabled(bool enabled) async {
    // A load still in flight would land after this and put the stored value
    // back, in the switch and in the gate.
    await future.then((_) {}, onError: (_) {});
    InputGate.update(enabled: enabled);
    state = AsyncData(enabled);
    await storage_api.saveSetting(
      key: 'input_threshold',
      value: enabled ? 'true' : 'false',
    );
  }
}

class InputThresholdDbNotifier extends AsyncNotifier<double> {
  @override
  Future<double> build() async {
    final val = await storage_api.loadSetting(key: 'input_threshold_db');
    final db = (double.tryParse(val ?? '') ?? kInputThresholdDefaultDb)
        .clamp(kInputThresholdMinDb, kInputThresholdMaxDb)
        .toDouble();
    InputGate.update(thresholdDb: db);
    return db;
  }

  /// Applies [db] at once; [persist] false while a slider is still moving.
  Future<void> setThreshold(double db, {bool persist = true}) async {
    final clamped =
        db.clamp(kInputThresholdMinDb, kInputThresholdMaxDb).toDouble();
    // As setEnabled: never under a load still in flight.
    await future.then((_) {}, onError: (_) {});
    InputGate.update(thresholdDb: clamped);
    state = AsyncData(clamped);
    if (!persist) return;
    await storage_api.saveSetting(
      key: 'input_threshold_db',
      value: clamped.toStringAsFixed(0),
    );
  }
}

/// Received screen-share audio volume, in UI percent (0-200). Playback gain is
/// percent/200: 100% = the -6 dB calibration that sits mastered content just
/// under the voice chain's -16 LUFS target, 200% = the source's own loudness
/// (never past unity, so it can't clip). Applied with voice-activity ducking.
const double kShareAudioVolumeDefault = 100.0;

final shareAudioVolumeProvider =
    AsyncNotifierProvider<ShareAudioVolumeNotifier, double>(
        ShareAudioVolumeNotifier.new);

class ShareAudioVolumeNotifier extends AsyncNotifier<double> {
  @override
  Future<double> build() async {
    final val = await storage_api.loadSetting(key: 'share_audio_volume');
    if (val == null || val.isEmpty) return kShareAudioVolumeDefault;
    return (double.tryParse(val) ?? kShareAudioVolumeDefault)
        .clamp(0.0, 200.0);
  }

  Future<void> setVolume(double percent) async {
    final clamped = percent.clamp(0.0, 200.0).toDouble();
    await storage_api.saveSetting(
      key: 'share_audio_volume',
      value: clamped.toStringAsFixed(0),
    );
    state = AsyncData(clamped);
  }
}

/// Duck received screen-share audio by −10 dB while anyone in the call is
/// speaking (MV6-style sidechain off the existing VAD). Default ON — this is
/// what keeps voices on top of shared music without burying the share.
final shareAudioDuckProvider =
    AsyncNotifierProvider<ShareAudioDuckNotifier, bool>(
        ShareAudioDuckNotifier.new);

class ShareAudioDuckNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async {
    final val = await storage_api.loadSetting(key: 'share_audio_duck');
    if (val == null || val.isEmpty) return true;
    return val != 'false';
  }

  Future<void> setEnabled(bool enabled) async {
    await storage_api.saveSetting(
      key: 'share_audio_duck',
      value: enabled ? 'true' : 'false',
    );
    state = AsyncData(enabled);
  }
}

/// Voice enhancement: the native EQ + compressor + limiter chain applied to the
/// mic AFTER WebRTC's AGC. Default ON, which is what makes any mic land at a
/// consistent full loudness with no setup; OFF falls back to flat makeup gain
/// + limiter. All parameters are static, so the two paths can be A/B'd live.
final voiceEnhanceProvider =
    AsyncNotifierProvider<VoiceEnhanceNotifier, bool>(VoiceEnhanceNotifier.new);

class VoiceEnhanceNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async {
    final val = await storage_api.loadSetting(key: 'voice_enhance');
    if (val == null || val.isEmpty) return true;
    return val != 'false';
  }

  Future<void> setEnabled(bool enabled) async {
    await storage_api.saveSetting(
      key: 'voice_enhance',
      value: enabled ? 'true' : 'false',
    );
    state = AsyncData(enabled);
  }
}

/// Voice-enhancement strength, in UI percent, driving the compressor makeup
/// gain live: 100% = +12 dB, 0% = no loudness boost, 150% = +18 dB (the -1 dBFS
/// limiter still caps peaks). Default 30%, the device-tested clarity setting.
const double kEnhanceStrengthMin = 0.0;
const double kEnhanceStrengthMax = 150.0;
const double kEnhanceStrengthDefault = 30.0;

/// The makeup gain (dB) the native chain applies at 100% strength.
const double kEnhanceMakeupDbAt100 = 12.0;

/// Maps the strength percent to the native chain's makeup gain in dB.
double enhanceStrengthToMakeupDb(double percent) =>
    kEnhanceMakeupDbAt100 * percent / 100.0;

final voiceEnhanceStrengthProvider =
    AsyncNotifierProvider<VoiceEnhanceStrengthNotifier, double>(
        VoiceEnhanceStrengthNotifier.new);

class VoiceEnhanceStrengthNotifier extends AsyncNotifier<double> {
  @override
  Future<double> build() async {
    final val = await storage_api.loadSetting(key: 'voice_enhance_strength');
    if (val == null || val.isEmpty) return kEnhanceStrengthDefault;
    return (double.tryParse(val) ?? kEnhanceStrengthDefault)
        .clamp(kEnhanceStrengthMin, kEnhanceStrengthMax);
  }

  Future<void> setStrength(double percent) async {
    final clamped = percent.clamp(kEnhanceStrengthMin, kEnhanceStrengthMax);
    await storage_api.saveSetting(
      key: 'voice_enhance_strength',
      value: clamped.toStringAsFixed(0),
    );
    state = AsyncData(clamped);
  }
}

/// Dynamic mode, the auto-level: a slow speech-gated RMS meter servos the input
/// trim so any mic converges to the calibrated speech level, at 30% strength.
/// Locks the manual gain/strength sliders while active. Default ON.
final voiceEnhanceDynamicProvider =
    AsyncNotifierProvider<VoiceEnhanceDynamicNotifier, bool>(
        VoiceEnhanceDynamicNotifier.new);

class VoiceEnhanceDynamicNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async {
    final val = await storage_api.loadSetting(key: 'voice_enhance_dynamic');
    if (val == null || val.isEmpty) return true;
    return val != 'false';
  }

  Future<void> setEnabled(bool enabled) async {
    await storage_api.saveSetting(
      key: 'voice_enhance_dynamic',
      value: enabled ? 'true' : 'false',
    );
    state = AsyncData(enabled);
  }
}

/// Whether a phone's 1:1 voice call starts on the loudspeaker (#154); off = the
/// earpiece. Video calls and voice rooms start loud either way, and a headset
/// beats both (`AudioRoutes.preferLoudRoute`). Local to this device.
final startCallsOnSpeakerProvider =
    AsyncNotifierProvider<StartCallsOnSpeakerNotifier, bool>(
        StartCallsOnSpeakerNotifier.new);

const bool kStartCallsOnSpeakerDefault = true;

class StartCallsOnSpeakerNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async {
    final val = await storage_api.loadSetting(key: 'start_calls_on_speaker');
    if (val == null || val.isEmpty) return kStartCallsOnSpeakerDefault;
    return val == 'true';
  }

  /// Rethrows on a persistence failure; call sites show it.
  Future<void> setEnabled(bool enabled) async {
    await storage_api.saveSetting(
      key: 'start_calls_on_speaker',
      value: enabled ? 'true' : 'false',
    );
    state = AsyncData(enabled);
  }
}

/// Whether joining a voice room asks first when it would leave people behind
/// in ours (#106). Local to this device.
final askBeforeVoiceSwitchProvider =
    AsyncNotifierProvider<AskBeforeVoiceSwitchNotifier, bool>(
        AskBeforeVoiceSwitchNotifier.new);

const bool kAskBeforeVoiceSwitchDefault = true;

class AskBeforeVoiceSwitchNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async {
    final val = await storage_api.loadSetting(key: 'voice_switch_ask');
    if (val == null || val.isEmpty) return kAskBeforeVoiceSwitchDefault;
    return val == 'true';
  }

  /// Rethrows on a persistence failure; call sites show it.
  Future<void> setEnabled(bool enabled) async {
    await storage_api.saveSetting(
      key: 'voice_switch_ask',
      value: enabled ? 'true' : 'false',
    );
    state = AsyncData(enabled);
  }
}

/// AI noise suppression: removes keyboard/fan/room noise from the outgoing mic
/// at the HEAD of the capture chain (post-AEC). While ON, WebRTC's legacy NS is
/// disabled in the capture constraints (double suppression = artifacts) and the
/// services fall back to it when the engine can't run.
final noiseSuppressAiProvider =
    AsyncNotifierProvider<NoiseSuppressAiNotifier, bool>(
        NoiseSuppressAiNotifier.new);

/// On for everyone who never chose: the enhancement chain's speech gate reads RNNoise's
/// voice probability, and without it the upward boost lifts fans and breath.
const bool kNoiseSuppressAiDefault = true;

class NoiseSuppressAiNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async {
    final val = await storage_api.loadSetting(key: 'noise_suppress_ai');
    if (val == null || val.isEmpty) return kNoiseSuppressAiDefault;
    return val == 'true';
  }

  Future<void> setEnabled(bool enabled) async {
    await storage_api.saveSetting(
      key: 'noise_suppress_ai',
      value: enabled ? 'true' : 'false',
    );
    state = AsyncData(enabled);
  }
}

/// AI noise-suppression engine ('rnnoise' | 'dfn3'). RNNoise is the default
/// everywhere (instant init, ~1 MB, trivial CPU); DeepFilterNet3 stays behind
/// the desktop advanced selector (better quality, slow model load, ~10x CPU).
/// Switching mid-call swaps the engine in place: no re-capture, no reneg.
const kNoiseSuppressEngineRnnoise = 'rnnoise';
const kNoiseSuppressEngineDfn3 = 'dfn3';

/// Maps the persisted engine pref onto the native engine id
/// (Helper.nsEngineRnnoise / Helper.nsEngineDfn3 in the fork).
int noiseSuppressEngineToNative(String engine) =>
    engine == kNoiseSuppressEngineDfn3 ? 1 : 0;

final noiseSuppressEngineProvider =
    AsyncNotifierProvider<NoiseSuppressEngineNotifier, String>(
        NoiseSuppressEngineNotifier.new);

class NoiseSuppressEngineNotifier extends AsyncNotifier<String> {
  @override
  Future<String> build() async {
    final val = await storage_api.loadSetting(key: 'noise_suppress_engine');
    if (val == kNoiseSuppressEngineDfn3) return kNoiseSuppressEngineDfn3;
    return kNoiseSuppressEngineRnnoise;
  }

  Future<void> setEngine(String engine) async {
    await storage_api.saveSetting(
      key: 'noise_suppress_engine',
      value: engine,
    );
    state = AsyncData(engine);
  }
}

/// Custom ringtone file path for incoming calls. Null = default system sound.
final ringtonePathProvider =
    AsyncNotifierProvider<RingtonePathNotifier, String?>(
        RingtonePathNotifier.new);

class RingtonePathNotifier extends AsyncNotifier<String?> {
  @override
  Future<String?> build() async {
    final val = await storage_api.loadSetting(key: 'ringtone_path');
    return (val == null || val.isEmpty) ? null : val;
  }

  Future<void> setPath(String? path) async {
    await storage_api.saveSetting(
      key: 'ringtone_path',
      value: path ?? '',
    );
    state = AsyncData(path);
  }
}

/// Cached ringtone duration in seconds. Avoids re-probing the file each
/// time the trim dialog opens. Updated when a new file is selected.
final ringtoneDurationProvider =
    AsyncNotifierProvider<RingtoneDurationNotifier, double>(
        RingtoneDurationNotifier.new);

class RingtoneDurationNotifier extends AsyncNotifier<double> {
  @override
  Future<double> build() async {
    final val = await storage_api.loadSetting(key: 'ringtone_duration');
    if (val == null || val.isEmpty) return 0;
    return double.tryParse(val) ?? 0;
  }

  Future<void> setDuration(double seconds) async {
    await storage_api.saveSetting(
      key: 'ringtone_duration',
      value: seconds.toStringAsFixed(1),
    );
    state = AsyncData(seconds);
  }
}

/// Ringtone volume (0.0 to 1.0). Default: 0.5.
final ringtoneVolumeProvider =
    AsyncNotifierProvider<RingtoneVolumeNotifier, double>(
        RingtoneVolumeNotifier.new);

class RingtoneVolumeNotifier extends AsyncNotifier<double> {
  @override
  Future<double> build() async {
    final val = await storage_api.loadSetting(key: 'ringtone_volume');
    final volume =
        (val == null || val.isEmpty) ? 0.5 : (double.tryParse(val) ?? 0.5);
    // The outgoing-call ringback plays from SoundService (no ref there).
    SoundService.ringtoneVolume = volume;
    return volume;
  }

  Future<void> setVolume(double volume) async {
    SoundService.ringtoneVolume = volume;
    await storage_api.saveSetting(
      key: 'ringtone_volume',
      value: volume.toStringAsFixed(2),
    );
    state = AsyncData(volume);
  }
}

/// Ringtone clip start offset in seconds. Default: 0.
final ringtoneStartProvider =
    AsyncNotifierProvider<RingtoneStartNotifier, double>(
        RingtoneStartNotifier.new);

class RingtoneStartNotifier extends AsyncNotifier<double> {
  @override
  Future<double> build() async {
    final val = await storage_api.loadSetting(key: 'ringtone_start');
    if (val == null || val.isEmpty) return 0.0;
    return double.tryParse(val) ?? 0.0;
  }

  Future<void> setStart(double seconds) async {
    await storage_api.saveSetting(
      key: 'ringtone_start',
      value: seconds.toStringAsFixed(1),
    );
    state = AsyncData(seconds);
  }
}

/// Ringtone clip end offset in seconds. Default: 30 (or song duration if shorter).
final ringtoneEndProvider =
    AsyncNotifierProvider<RingtoneEndNotifier, double>(
        RingtoneEndNotifier.new);

class RingtoneEndNotifier extends AsyncNotifier<double> {
  @override
  Future<double> build() async {
    final val = await storage_api.loadSetting(key: 'ringtone_end');
    if (val == null || val.isEmpty) return 30.0;
    return double.tryParse(val) ?? 30.0;
  }

  Future<void> setEnd(double seconds) async {
    await storage_api.saveSetting(
      key: 'ringtone_end',
      value: seconds.toStringAsFixed(1),
    );
    state = AsyncData(seconds);
  }
}

/// What "on" pushes to Rust: everything that can be sent, since nothing over
/// the send limit leaves. Rust's own default is the same figure.
const int kAutoDownloadOnMb = kMaxFileSendBytes ~/ (1024 * 1024);

const _kAutoDownloadKey = 'auto_download_threshold_mb';

/// Automatic downloads on or off (issue #41), pushed to Rust via
/// setAutoDownloadConfig as [kAutoDownloadOnMb] or 0. Stored under the old
/// slider's key: any value but 0 reads as on, nothing stored is on.
final autoDownloadOnProvider =
    AsyncNotifierProvider<AutoDownloadOnNotifier, bool>(
        AutoDownloadOnNotifier.new);

class AutoDownloadOnNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async {
    final val = await storage_api.loadSetting(key: _kAutoDownloadKey);
    if (val == null || val.isEmpty) return true;
    final mb = int.tryParse(val.trim());
    if (mb == 0) return false;
    // An old slider value (169, 2048) is rewritten, so the push fetch node,
    // which reads this row itself, never sees more than the send limit.
    if (mb != kAutoDownloadOnMb) {
      storage_api
          .saveSetting(key: _kAutoDownloadKey, value: '$kAutoDownloadOnMb')
          .catchError((_) {});
    }
    return true;
  }

  Future<void> setOn(bool on) async {
    await storage_api.saveSetting(
      key: _kAutoDownloadKey,
      value: on ? '$kAutoDownloadOnMb' : '0',
    );
    state = AsyncData(on);
    final overrides = await ref
        .read(autoDownloadOverridesProvider.future)
        .catchError((_) => const <String, bool>{});
    await pushAutoDownloadConfig(on: on, overrides: overrides);
  }

  /// Pushes the saved config into Rust (from _bootstrap). An unreadable
  /// setting pushes on, the permissive default Rust starts with anyway.
  Future<void> pushToNode() async {
    final on = await future.catchError((_) => true);
    final overrides = await ref
        .read(autoDownloadOverridesProvider.future)
        .catchError((_) => const <String, bool>{});
    await pushAutoDownloadConfig(on: on, overrides: overrides);
  }
}

/// Per-conversation auto-download overrides (issue #41). Keys are
/// `dm:{master}` / `server:{server_id}`; false = never here, true = here even
/// when the global switch is off. Absent = follow the global. One JSON object.
final autoDownloadOverridesProvider =
    AsyncNotifierProvider<AutoDownloadOverridesNotifier, Map<String, bool>>(
        AutoDownloadOverridesNotifier.new);

class AutoDownloadOverridesNotifier extends AsyncNotifier<Map<String, bool>> {
  @override
  Future<Map<String, bool>> build() async {
    final val = await storage_api.loadSetting(key: 'auto_download_overrides');
    if (val == null || val.isEmpty) return const {};
    try {
      final decoded = jsonDecode(val) as Map<String, dynamic>;
      return decoded.map((k, v) => MapEntry(k, v == true));
    } catch (_) {
      return const {};
    }
  }

  /// `null` removes the override (follow the global setting).
  Future<void> setOverride(String contextKey, bool? autoDownload) async {
    final current = Map<String, bool>.from(state.valueOrNull ?? const {});
    if (autoDownload == null) {
      current.remove(contextKey);
    } else {
      current[contextKey] = autoDownload;
    }
    await storage_api.saveSetting(
      key: 'auto_download_overrides',
      value: jsonEncode(current),
    );
    state = AsyncData(current);
    final on = await ref
        .read(autoDownloadOnProvider.future)
        .catchError((_) => true);
    await pushAutoDownloadConfig(on: on, overrides: current);
  }
}

/// Push the combined auto-download config into Rust. Called from _bootstrap
/// (explicitly — never rely on a lazy provider build reaching Rust, same rule
/// as setRelayUrl) and after every switch/override change.
Future<void> pushAutoDownloadConfig({
  required bool on,
  required Map<String, bool> overrides,
}) async {
  await network_api
      .setAutoDownloadConfig(
        thresholdMb: on ? kAutoDownloadOnMb : 0,
        overridesJson: jsonEncode(overrides),
      )
      .catchError((_) {});
}

/// Effective auto-download limit in MB for one conversation
/// (`dm:{master}` / `server:{server_id}`): [kAutoDownloadOnMb] or 0 = off.
/// Mirrors the Rust-side `effective_auto_download_mb` — keep the two in sync.
int effectiveAutoDownloadMb(WidgetRef ref, String contextKey) =>
    _effectiveAutoDownloadMb(
      ref.watch(autoDownloadOnProvider).valueOrNull ?? true,
      ref.watch(autoDownloadOverridesProvider).valueOrNull ?? const {},
      contextKey,
    );

/// Read-only variant for providers/notifiers holding a [Ref].
int effectiveAutoDownloadMbRead(Ref ref, String contextKey) =>
    _effectiveAutoDownloadMb(
      ref.read(autoDownloadOnProvider).valueOrNull ?? true,
      ref.read(autoDownloadOverridesProvider).valueOrNull ?? const {},
      contextKey,
    );

int _effectiveAutoDownloadMb(
    bool on, Map<String, bool> overrides, String contextKey) {
  final override = overrides[contextKey];
  if (override == false) return 0;
  if (override == true || on) return kAutoDownloadOnMb;
  return 0;
}

/// Ceiling for a recorded voice note, in bytes. Opus at speech bitrate makes
/// 8 MiB many minutes of talking and still far under a smuggled payload.
/// Mirrors the Rust twin's cap on the same exemption.
const int kVoiceNoteMaxBytes = 8 * 1024 * 1024;

/// True when an attachment is a genuine recorded voice note, and may therefore
/// skip the auto-download gate the way text does.
///
/// Every fact has to agree: the header's voice flag, the recorder's name shape,
/// the `ogg` extension and a plausible size. The name alone lets a sender label
/// any bytes `voice_x.ogg` and have them pulled and opened without a tap.
bool isGenuineVoiceNote({
  required bool voice,
  required String name,
  required String ext,
  required int sizeBytes,
}) {
  return voice &&
      isVoiceMessageFile(name) &&
      ext.toLowerCase() == 'ogg' &&
      sizeBytes <= kVoiceNoteMaxBytes;
}

/// Vault cache size cap in MB. Files downloaded from server channels are
/// LRU-evicted when the cache exceeds this limit. Default: 1024 MB (1 GB).
final vaultCacheCapProvider =
    AsyncNotifierProvider<VaultCacheCapNotifier, int>(
        VaultCacheCapNotifier.new);

class VaultCacheCapNotifier extends AsyncNotifier<int> {
  @override
  Future<int> build() async {
    final val = await storage_api.loadSetting(key: 'vault_cache_cap_mb');
    if (val != null && val.isNotEmpty) {
      final mb = int.tryParse(val);
      if (mb != null && mb >= 256) return mb;
    }
    return 1024;
  }

  Future<void> setCap(int mb) async {
    final clamped = mb.clamp(256, 10240);
    await storage_api.saveSetting(
      key: 'vault_cache_cap_mb',
      value: clamped.toString(),
    );
    state = AsyncData(clamped);
  }
}

/// Downloaded-files cache cap in MB. Oldest bytes in `~/hollow/files/` are
/// LRU-evicted past the limit; signed headers are kept, so messages stay
/// re-downloadable. Default: 5120 MB. Surfaced by the Storage Manager.
final filesCacheCapProvider =
    AsyncNotifierProvider<FilesCacheCapNotifier, int>(
        FilesCacheCapNotifier.new);

class FilesCacheCapNotifier extends AsyncNotifier<int> {
  @override
  Future<int> build() async {
    final val = await storage_api.loadSetting(key: 'files_cache_cap_mb');
    if (val != null && val.isNotEmpty) {
      final mb = int.tryParse(val);
      if (mb != null && mb >= 512) return mb;
    }
    return 5120;
  }

  Future<void> setCap(int mb) async {
    final clamped = mb.clamp(512, 51200);
    await storage_api.saveSetting(
      key: 'files_cache_cap_mb',
      value: clamped.toString(),
    );
    state = AsyncData(clamped);
  }
}

/// Asset blob cache cap in MB (emotes, stickers, GIFs, banners). LRU-evicted
/// past the cap; hashes still referenced by a personal set or a server's CRDT
/// state are never evicted. Default: 512 MB.
final assetCacheCapProvider =
    AsyncNotifierProvider<AssetCacheCapNotifier, int>(
        AssetCacheCapNotifier.new);

class AssetCacheCapNotifier extends AsyncNotifier<int> {
  @override
  Future<int> build() async {
    final val = await storage_api.loadSetting(key: 'asset_cache_cap_mb');
    if (val != null && val.isNotEmpty) {
      final mb = int.tryParse(val);
      if (mb != null && mb >= 64) return mb;
    }
    return 512;
  }

  Future<void> setCap(int mb) async {
    final clamped = mb.clamp(64, 4096);
    await storage_api.saveSetting(
      key: 'asset_cache_cap_mb',
      value: clamped.toString(),
    );
    state = AsyncData(clamped);
  }
}

/// Whether the user wants to appear invisible (offline) to others.
/// Synchronous state — loaded eagerly during bootstrap, persisted on toggle.
class InvisibleModeNotifier extends Notifier<bool> {
  @override
  bool build() => false;

  /// Load persisted value from DB. Called during bootstrap (fire-and-forget).
  Future<void> load() async {
    try {
      final val = await storage_api.loadSetting(key: 'invisible_mode');
      debugPrint('[HOLLOW] invisibleMode.load() → raw="$val" → ${val == "true"}');
      state = val == 'true';
    } catch (e) {
      debugPrint('[HOLLOW] invisibleMode.load() failed: $e');
    }
  }

  Future<void> setInvisible(bool value) async {
    debugPrint('[HOLLOW] invisibleMode.setInvisible($value)');
    state = value;
    await storage_api.saveSetting(
      key: 'invisible_mode',
      value: value.toString(),
    );
    try {
      await network_api.setInvisible(invisible: value);
    } catch (_) {}
  }
}

final invisibleModeProvider =
    NotifierProvider<InvisibleModeNotifier, bool>(InvisibleModeNotifier.new);

/// "Always relay calls": force every real-time peer connection through the TURN
/// relay so co-participants never learn this device's IP address.
///
/// On a direct ICE path both sides see each other's addresses; DTLS + SFrame
/// protect content, not network addresses. Default OFF, because direct paths
/// are the point of P2P and forcing the relay costs latency and bandwidth.
class AlwaysRelayCallsNotifier extends Notifier<bool> {
  @override
  bool build() => false;

  /// The value this process started with. New legs read [state] at once; a
  /// call opened before a change keeps its route until a restart.
  bool _applied = false;

  /// Whether the saved value differs from the one this process started with.
  bool get needsRestart => state != _applied;

  /// Load persisted value from DB during bootstrap, BEFORE the node starts: a
  /// peer connection built before this lands would use the wrong policy.
  Future<void> load() async {
    try {
      final val = await storage_api.loadSetting(key: 'always_relay_calls');
      state = val == 'true';
    } catch (e) {
      debugPrint('[HOLLOW] alwaysRelayCalls.load() failed: $e');
    }
    _applied = state;
  }

  /// Persist the flag. Deliberately does NOT swallow a save failure — call
  /// sites await and toast, so a silently-unsaved privacy setting can't happen.
  Future<void> setEnabled(bool value) async {
    state = value;
    await storage_api.saveSetting(
      key: 'always_relay_calls',
      value: value.toString(),
    );
    ref.read(legSettingLandedProvider.notifier).state++;
  }
}

final alwaysRelayCallsProvider =
    NotifierProvider<AlwaysRelayCallsNotifier, bool>(
        AlwaysRelayCallsNotifier.new);

/// Bumped once a toggle the leg verdict reads is saved where Rust reads it:
/// each toggle's own state moves before the write.
final legSettingLandedProvider = StateProvider<int>((_) => 0);

/// Settings key of [directWithNonFriendsProvider]; the Rust node reads the
/// same row (`node/ice_privacy.rs`).
const kDirectWithNonFriendsKey = 'direct_with_non_friends';

/// "Direct connections with non-friends" (HOL-SEC-237): lets a leg with someone
/// who is not a friend or one of our devices connect directly. Default OFF,
/// so those legs are relay-only and the far side never learns our address.
class DirectWithNonFriendsNotifier extends Notifier<bool> {
  @override
  bool build() => false;

  bool _applied = false;

  /// Whether the saved value differs from the one this process started with.
  bool get needsRestart => state != _applied;

  /// Loaded during bootstrap BEFORE the node starts, like Always relay.
  Future<void> load() async {
    try {
      final val = await storage_api.loadSetting(key: kDirectWithNonFriendsKey);
      state = val == 'true';
    } catch (e) {
      debugPrint('[HOLLOW] directWithNonFriends.load() failed: $e');
    }
    _applied = state;
  }

  /// Persist the flag; a save failure is rethrown so the toggle can say so.
  Future<void> setEnabled(bool value) async {
    state = value;
    await storage_api.saveSetting(
      key: kDirectWithNonFriendsKey,
      value: value.toString(),
    );
    ref.read(legSettingLandedProvider.notifier).state++;
  }
}

final directWithNonFriendsProvider =
    NotifierProvider<DirectWithNonFriendsNotifier, bool>(
        DirectWithNonFriendsNotifier.new);

/// UI sound effects (issue #55). Default ON.
///
/// Mirrored into [SoundService]'s statics on every change: sounds fire from
/// inside notifiers where re-entering the provider container is not safe.
class SoundEffectsEnabledNotifier extends Notifier<bool> {
  @override
  bool build() => true;

  Future<void> load() async {
    try {
      final val = await storage_api.loadSetting(key: 'sound_effects_enabled');
      // Absent key = first run = enabled; only an explicit 'false' turns it off.
      state = val != 'false';
    } catch (e) {
      debugPrint('[HOLLOW] soundEffectsEnabled.load() failed: $e');
    }
    SoundService.enabled = state;
  }

  Future<void> setEnabled(bool value) async {
    state = value;
    SoundService.enabled = value;
    await storage_api.saveSetting(
      key: 'sound_effects_enabled',
      value: value.toString(),
    );
  }
}

final soundEffectsEnabledProvider =
    NotifierProvider<SoundEffectsEnabledNotifier, bool>(
        SoundEffectsEnabledNotifier.new);

/// UI sound effects volume (0.0–1.0). Default 0.5 — same as the ringtone.
class SoundEffectsVolumeNotifier extends Notifier<double> {
  @override
  double build() => 0.5;

  Future<void> load() async {
    try {
      final val = await storage_api.loadSetting(key: 'sound_effects_volume');
      if (val != null && val.isNotEmpty) {
        state = (double.tryParse(val) ?? 0.5).clamp(0.0, 1.0);
      }
    } catch (e) {
      debugPrint('[HOLLOW] soundEffectsVolume.load() failed: $e');
    }
    SoundService.volume = state;
  }

  Future<void> setVolume(double value) async {
    final v = value.clamp(0.0, 1.0);
    state = v;
    SoundService.volume = v;
    await storage_api.saveSetting(
      key: 'sound_effects_volume',
      value: v.toStringAsFixed(2),
    );
  }
}

final soundEffectsVolumeProvider =
    NotifierProvider<SoundEffectsVolumeNotifier, double>(
        SoundEffectsVolumeNotifier.new);

/// Description shown under the "Always relay calls" toggle on desktop AND
/// mobile, so the two can't drift.
const String alwaysRelayCallsDescription =
    'Routes calls, video, screen share and file transfers through the relay so '
    'other participants never see your IP address. May reduce quality and '
    'increase latency. Restart is required.';

/// Peer media forwarding: this desktop may serve as a blind packet forwarder for
/// screen shares it watches, carrying the stream to viewers who can't connect
/// directly. ON by default; desktop only. It relays SFrame CIPHERTEXT it can
/// already decrypt as a watcher, so serving costs upload bandwidth, never
/// privacy. Pushed to Rust after node start and on every toggle.
class PeerForwardingNotifier extends Notifier<bool> {
  @override
  bool build() => true;

  /// Load persisted value. Default-ON: only an explicit 'false' disables.
  Future<void> load() async {
    try {
      final val = await storage_api.loadSetting(key: 'peer_media_forwarding');
      state = val != 'false';
    } catch (e) {
      debugPrint('[HOLLOW] peerForwarding.load() failed: $e');
    }
  }

  /// Push the current value into the node; Rust defaults to disabled until told.
  Future<void> pushToNode() async {
    try {
      await network_api.setPeerForwardingEnabled(enabled: state);
    } catch (e) {
      debugPrint('[HOLLOW] peerForwarding.pushToNode() failed: $e');
    }
  }

  /// Persist + push. Does NOT swallow a save failure: call sites await and toast.
  /// Disabling mid-serve tears active forwarding down (viewers heal elsewhere).
  Future<void> setEnabled(bool value) async {
    state = value;
    await storage_api.saveSetting(
      key: 'peer_media_forwarding',
      value: value.toString(),
    );
    await pushToNode();
  }
}

final peerForwardingProvider = NotifierProvider<PeerForwardingNotifier, bool>(
    PeerForwardingNotifier.new);

/// Description under the "Peer media forwarding" toggle (desktop settings).
const String peerForwardingDescription =
    'While you watch a screen share, help carry it to viewers who can\'t '
    'connect directly, instead of routing them through the relay server. '
    'Streams stay end-to-end encrypted; helping costs some upload bandwidth. '
    'Desktop only.';

/// Offline inbox retention window in DAYS (1 / 3 / 7). Only meaningful while
/// [offlineInboxProvider] is enabled; the relay clamps server-side too.
class OfflineInboxRetentionNotifier extends Notifier<int> {
  @override
  int build() => 3;

  /// Load persisted value from DB. Called during bootstrap BEFORE
  /// [OfflineInboxNotifier.load] so the enable re-apply reads the right days.
  Future<void> load() async {
    try {
      final val = await storage_api.loadSetting(key: 'offline_inbox_retention_days');
      final days = int.tryParse(val ?? '') ?? 0;
      if (days == 1 || days == 3 || days == 7) state = days;
    } catch (_) {}
  }

  Future<void> setDays(int days) async {
    if (days != 1 && days != 3 && days != 7) return;
    state = days;
    await storage_api.saveSetting(
      key: 'offline_inbox_retention_days',
      value: days.toString(),
    );
    // Re-register with the relay if the feature is on.
    if (ref.read(offlineInboxProvider)) {
      try {
        await network_api.setOfflineInbox(
          enabled: true,
          retentionSecs: days * 86400,
        );
      } catch (_) {}
    }
  }
}

final offlineInboxRetentionProvider =
    NotifierProvider<OfflineInboxRetentionNotifier, int>(
        OfflineInboxRetentionNotifier.new);

/// Offline inbox ("offline message delivery"), ON by default at 3 days: users
/// won't discover the toggle and would assume offline delivery is broken.
/// While enabled the relay keeps encrypted DM text + file cards for this device
/// for the chosen retention and replays them on connect. Text and metadata
/// only, never bytes; the relay holds ciphertext it cannot read or forge. Its
/// registry is RAM-only, so the FFI is re-applied on every app start.
class OfflineInboxNotifier extends Notifier<bool> {
  @override
  bool build() => true;

  /// Load persisted value + re-register with the relay during bootstrap, after
  /// the node started. A never-touched setting defaults ON.
  Future<void> load() async {
    try {
      final val = await storage_api.loadSetting(key: 'offline_inbox_enabled');
      if (val != null && val.isNotEmpty) state = val == 'true';
      if (state) await _apply();
    } catch (_) {}
  }

  Future<void> setEnabled(bool value) async {
    state = value;
    await storage_api.saveSetting(
      key: 'offline_inbox_enabled',
      value: value.toString(),
    );
    await _apply();
  }

  Future<void> _apply() async {
    final days = ref.read(offlineInboxRetentionProvider);
    try {
      await network_api.setOfflineInbox(
        enabled: state,
        retentionSecs: days * 86400,
      );
    } catch (_) {} // node not running yet — bootstrap re-applies after start
  }
}

final offlineInboxProvider =
    NotifierProvider<OfflineInboxNotifier, bool>(OfflineInboxNotifier.new);

/// Voice input mode values for [voiceInputModeProvider].
const String kVoiceInputActivity = 'activity';
const String kVoiceInputPtt = 'ptt';

/// How the mic transmits in calls: 'activity' (always-on, default) or 'ptt'
/// (push-to-talk — mic only transmits while the PTT key is held).
final voiceInputModeProvider =
    AsyncNotifierProvider<VoiceInputModeNotifier, String>(
        VoiceInputModeNotifier.new);

class VoiceInputModeNotifier extends AsyncNotifier<String> {
  @override
  Future<String> build() async {
    final val = await storage_api.loadSetting(key: 'voice_input_mode');
    return val == kVoiceInputPtt ? kVoiceInputPtt : kVoiceInputActivity;
  }

  Future<void> setMode(String mode) async {
    final v = mode == kVoiceInputPtt ? kVoiceInputPtt : kVoiceInputActivity;
    await storage_api.saveSetting(key: 'voice_input_mode', value: v);
    state = AsyncData(v);
  }
}

/// Push-to-talk release delay in milliseconds — how long the mic stays open
/// after the key is released, so word endings aren't clipped.
const int kPttReleaseDefaultMs = 200;

final pttReleaseDelayProvider =
    AsyncNotifierProvider<PttReleaseDelayNotifier, int>(
        PttReleaseDelayNotifier.new);

class PttReleaseDelayNotifier extends AsyncNotifier<int> {
  @override
  Future<int> build() async {
    final val = await storage_api.loadSetting(key: 'ptt_release_ms');
    if (val == null || val.isEmpty) return kPttReleaseDefaultMs;
    return (int.tryParse(val) ?? kPttReleaseDefaultMs).clamp(0, 1000);
  }

  Future<void> setDelay(int ms) async {
    final clamped = ms.clamp(0, 1000);
    await storage_api.saveSetting(
      key: 'ptt_release_ms',
      value: clamped.toString(),
    );
    state = AsyncData(clamped);
  }
}

/// Serialized [HotkeyBinding] strings (e.g. 'ctrl+space'); empty = unbound.
class KeybindNotifier extends AsyncNotifier<String> {
  final String storageKey;
  final String defaultBinding;
  KeybindNotifier(this.storageKey, this.defaultBinding);

  @override
  Future<String> build() async {
    final val = await storage_api.loadSetting(key: storageKey);
    if (val == null || val.isEmpty) return defaultBinding;
    return val;
  }

  Future<void> setBinding(String serialized) async {
    await storage_api.saveSetting(key: storageKey, value: serialized);
    state = AsyncData(serialized);
  }
}

/// Push-to-talk key (hold to transmit). Default Ctrl+Space.
final pttKeybindProvider = AsyncNotifierProvider<KeybindNotifier, String>(
    () => KeybindNotifier('ptt_keybind', 'ctrl+space'));

/// Mute-toggle hotkey. Default Ctrl+Shift+M (the member panel moved to
/// Ctrl+Shift+P to give the Discord muscle-memory combo to mute).
final muteKeybindProvider = AsyncNotifierProvider<KeybindNotifier, String>(
    () => KeybindNotifier('mute_keybind', 'ctrl+shift+m'));

/// Deafen-toggle hotkey. Default Ctrl+Shift+D.
final deafenKeybindProvider = AsyncNotifierProvider<KeybindNotifier, String>(
    () => KeybindNotifier('deafen_keybind', 'ctrl+shift+d'));

/// True while the settings keybind-capture field is armed — the hotkey
/// controller suspends so the capture never triggers live actions.
final keybindCaptureActiveProvider = StateProvider<bool>((_) => false);
