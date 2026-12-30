import 'dart:async';
import 'dart:io';

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart' as webrtc;
import 'package:hollow/src/core/providers/afk_room_provider.dart';
import 'package:hollow/src/core/services/system_idle.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/audio_route_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/camera_quality_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_slider.dart';
import 'package:hollow/src/ui/components/hollow_text_link.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/call/call_ringtone.dart';
import 'package:hollow/src/ui/dialogs/ringtone_clip_editor_dialog.dart';
import 'package:hollow/src/ui/settings/camera_blur_rows.dart';
import 'package:hollow/src/ui/settings/input_threshold_rows.dart';
import 'package:hollow/src/ui/settings/keybind_capture_field.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/voice_mic_test.dart';
import 'package:hollow/src/ui/settings/voice_processing_editor.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:win32audio/win32audio.dart' as win32audio;
import 'package:hollow/src/core/services/picked_copies.dart';

/// Settings > Audio & Video: devices, the voice chain, the microphone test,
/// push to talk and sounds.
/// Turns the "Switch voice room?" question back on after "Don't ask again"
/// (#106).
class VoiceSwitchPromptRow extends ConsumerWidget {
  const VoiceSwitchPromptRow({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return SettingsSwitchRow(
      title: 'Ask before switching voice rooms',
      subtitle: 'Asks first when switching would leave people behind in your '
          'voice room.',
      info: 'It also asks whenever you move between a voice room and a '
          'meeting, or from one meeting to another.',
      value: ref.watch(askBeforeVoiceSwitchProvider).valueOrNull ??
          kAskBeforeVoiceSwitchDefault,
      onChanged: (v) => ref
          .read(askBeforeVoiceSwitchProvider.notifier)
          .setEnabled(v)
          .catchError((Object e) {
        if (!context.mounted) return;
        HollowToast.show(
            context,
            friendlyError(e,
                fallback: "Couldn't save that setting. Try again."),
            type: HollowToastType.error);
      }),
    );
  }
}

/// Whether this computer goes to a server's AFK room by itself (#109). Not on a phone; a
/// computer that cannot tell that someone is away moves nobody, and says why.
class AfkMoveRow extends ConsumerWidget {
  const AfkMoveRow({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final support = ref.watch(idleSupportProvider);
    if (support == IdleSupport.phone) return const SizedBox.shrink();
    final works = support == IdleSupport.works;
    final stored = ref.watch(afkMoveEnabledProvider);
    return SettingsSwitchRow(
      title: "Move me to the AFK room when I'm away",
      subtitle: switch (support) {
        IdleSupport.wayland =>
          'Not available on Wayland, which does not tell apps when you are away.',
        IdleSupport.missing =>
          'Not available here. This computer does not tell apps when you are '
              'away.',
        _ => 'People in your voice room can tell that this computer was not in '
            'use.',
      },
      info: "A server can name one of its voice rooms as the AFK room. You go "
          'there after this computer had no input for the time the server set, '
          'if you did not speak, share or watch a screen either. A game '
          'controller may not count as input. How long you were away is never '
          'sent.',
      value: works && (stored.valueOrNull ?? true),
      onChanged: !works || !stored.hasValue
          ? null
          : (v) => ref
                  .read(afkMoveEnabledProvider.notifier)
                  .setEnabled(v)
                  .catchError((Object e) {
                if (!context.mounted) return;
                HollowToast.show(
                    context,
                    friendlyError(e,
                        fallback: "Couldn't save that setting. Try again."),
                    type: HollowToastType.error);
              }),
    );
  }
}

/// Only where calls can start on an earpiece (#154): not a desktop or tablet.
class StartCallsOnSpeakerRow extends ConsumerStatefulWidget {
  const StartCallsOnSpeakerRow({super.key});

  @override
  ConsumerState<StartCallsOnSpeakerRow> createState() =>
      _StartCallsOnSpeakerRowState();
}

class _StartCallsOnSpeakerRowState
    extends ConsumerState<StartCallsOnSpeakerRow> {
  @override
  void initState() {
    super.initState();
    // A read made before the message store opened failed and would stick for
    // the process, showing the default instead of the stored choice.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && ref.read(startCallsOnSpeakerProvider).hasError) {
        ref.invalidate(startCallsOnSpeakerProvider);
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final stored = ref.watch(startCallsOnSpeakerProvider);
    return SettingsSwitchRow(
      title: 'Start calls on the speaker',
      subtitle: 'Off, voice calls start on the earpiece.',
      info: 'Video calls and voice rooms start on the speaker either way, and a '
          'connected headset always comes first.',
      value: stored.valueOrNull ?? kStartCallsOnSpeakerDefault,
      onChanged: !stored.hasValue ? null : (v) => ref
          .read(startCallsOnSpeakerProvider.notifier)
          .setEnabled(v)
          .catchError((Object e) {
        if (!context.mounted) return;
        HollowToast.show(
            context,
            friendlyError(e,
                fallback: "Couldn't save that setting. Try again."),
            type: HollowToastType.error);
      }),
    );
  }
}

/// What our camera is asked for: "Camera resolution" and "Camera frame rate".
/// Fixed choices, since a camera's own list cannot be read everywhere.
class CameraQualityRows extends ConsumerStatefulWidget {
  const CameraQualityRows({super.key});

  @override
  ConsumerState<CameraQualityRows> createState() => _CameraQualityRowsState();
}

class _CameraQualityRowsState extends ConsumerState<CameraQualityRows> {
  @override
  void initState() {
    super.initState();
    // As in StartCallsOnSpeakerRow: a read made before the message store
    // opened failed and would stick for the process.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      if (ref.read(cameraResolutionProvider).hasError) {
        ref.invalidate(cameraResolutionProvider);
      }
      if (ref.read(cameraFrameRateProvider).hasError) {
        ref.invalidate(cameraFrameRateProvider);
      }
    });
  }

  void _save(Future<void> saving) {
    saving.catchError((Object e) {
      if (!mounted) return;
      HollowToast.show(
          context,
          friendlyError(e,
              fallback: "Couldn't save that setting. Try again."),
          type: HollowToastType.error);
    });
  }

  @override
  Widget build(BuildContext context) {
    final resolution = ref.watch(cameraResolutionProvider);
    final frameRate = ref.watch(cameraFrameRateProvider);
    final size = resolution.valueOrNull ?? cameraResolutionDefault;
    final rate = frameRate.valueOrNull ?? kCameraFrameRateDefault;
    // Linux opens a camera once per call ([CameraLane.deviceStaysOpen]).
    final waits = defaultTargetPlatform == TargetPlatform.linux;
    final inCall = waits &&
        (ref.watch(callProvider.select((c) => c.status != CallStatus.idle)) ||
            ref.watch(voiceChannelProvider.select((v) => v.isInVoiceChannel)));
    const sizeWaits =
        'Once your camera has been on, a bigger size waits for your next call.';
    const rateWaits =
        'Once your camera has been on, 60 fps waits for your next call.';
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        SettingsChoiceRow<CameraResolution>(
          title: 'Camera resolution',
          subtitle: inCall ? sizeWaits : _resolutionLine(size),
          info: 'With two or three people watching, each of them gets 720p at '
              'most. With four or more, each gets 480p, because every viewer '
              "is a separate upload. If your camera doesn't have the size you "
              'pick, Hollow uses the nearest one it has.'
              '${waits ? ' $sizeWaits' : ''}',
          value: size,
          options: [for (final r in CameraResolution.values) (r, r.label)],
          onChanged: !resolution.hasValue
              ? null
              : (r) => _save(
                  ref.read(cameraResolutionProvider.notifier).choose(r)),
        ),
        SettingsChoiceRow<CameraFrameRate>(
          title: 'Camera frame rate',
          subtitle: inCall ? rateWaits : _frameRateLine(rate),
          info: 'The picture goes back to 30 in a room with several people or '
              'when your upload is slow. Many cameras only reach 60 at a '
              'smaller size, and some never do.'
              '${waits ? ' $rateWaits' : ''}',
          value: rate,
          options: [for (final f in CameraFrameRate.values) (f, f.label)],
          onChanged: !frameRate.hasValue
              ? null
              : (f) =>
                  _save(ref.read(cameraFrameRateProvider.notifier).choose(f)),
        ),
      ],
    );
  }
}

String _resolutionLine(CameraResolution r) => switch (r) {
      CameraResolution.p480 => 'The smallest picture, light on data.',
      CameraResolution.p720 =>
        'Clear on a big screen, at about twice the data of 480p.',
      CameraResolution.p1080 => 'The sharpest picture. Uses the most data.',
    };

String _frameRateLine(CameraFrameRate f) => switch (f) {
      CameraFrameRate.fps30 => 'Enough for talking.',
      CameraFrameRate.fps60 =>
        'Smoother when you move. Uses more data and works this device harder.',
    };

class AudioVideoSettingsView extends ConsumerStatefulWidget {
  const AudioVideoSettingsView({super.key});

  @override
  ConsumerState<AudioVideoSettingsView> createState() =>
      _AudioVideoSettingsViewState();
}

/// Uniform shape for audio device listings, wrapping either a
/// `win32audio.AudioDevice` or a `webrtc.MediaDeviceInfo`.
typedef _AudioDeviceInfo = ({String id, String name, bool isActive});

const double _kDeviceFieldWidth = 260;
const double _kCompactSliderWidth = 120;
const double _kCompactReadoutWidth = 40;

/// Hotkeys need a keyboard, so push to talk is desktop only; mobile transmits
/// on voice activity (issue #38).
bool get _isDesktop =>
    !(debugAudioVideoOnPhone ?? (Platform.isAndroid || Platform.isIOS));

/// Draws the phone's page in a test, which runs on a computer.
@visibleForTesting
bool? debugAudioVideoOnPhone;

const String _kListFailed = "Couldn't list your devices";

class _AudioVideoSettingsViewState
    extends ConsumerState<AudioVideoSettingsView> {
  List<_AudioDeviceInfo> _audioInputs = [];
  List<_AudioDeviceInfo> _audioOutputs = [];
  List<webrtc.MediaDeviceInfo> _cameras = [];
  bool _loading = true;

  /// An enumerator threw: "No microphone found" would then be a guess.
  bool _audioListFailed = false;
  bool _cameraListFailed = false;

  /// The last look found no camera, so its choices would do nothing.
  bool _noCamera = false;
  AudioPlayer? _ringtonePreview;
  late final MicTestController _micTest = MicTestController(
    inCall: () =>
        ref.read(callProvider).status != CallStatus.idle ||
        ref.read(voiceChannelProvider).currentChannelId != null,
    inputDeviceId: () => ref.read(audioInputDeviceProvider).valueOrNull,
    deviceName: (id) {
      final matches = _audioInputs.where((d) => d.id == id);
      return matches.isEmpty ? null : '"${matches.first.name}"';
    },
    settings: () =>
        ref.read(voiceChainSettingsProvider).valueOrNull ??
        VoiceChainSettings.defaults,
    notify: (message, type) {
      if (mounted) HollowToast.show(context, message, type: type);
    },
  );

  @override
  void initState() {
    super.initState();
    // A phone routes audio itself (earpiece, speaker, headset) and picks its
    // camera in the call, so it lists no devices here.
    if (!_isDesktop) {
      _loading = false;
      return;
    }
    _loadDevices();
    // These providers may have cached defaults from before storage was ready,
    // so re-read from disk whenever the page opens.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      ref.invalidate(voiceInputModeProvider);
      ref.invalidate(pttKeybindProvider);
      ref.invalidate(muteKeybindProvider);
      ref.invalidate(deafenKeybindProvider);
      ref.invalidate(pttReleaseDelayProvider);
    });
  }

  @override
  void dispose() {
    _micTest.dispose();
    _stopRingtonePreview();
    super.dispose();
  }

  Future<void> _startRingtonePreview(double volume) async {
    final path = ref.read(ringtonePathProvider).valueOrNull;
    final hasCustom =
        path != null && path.isNotEmpty && File(path).existsSync();

    _ringtonePreview = AudioPlayer();
    await _ringtonePreview!.setReleaseMode(ReleaseMode.loop);
    await _ringtonePreview!.setVolume(volume);
    if (hasCustom) {
      await playRingtoneFile(_ringtonePreview!, path);
    } else {
      await _ringtonePreview!.play(AssetSource('sounds/default_ringtone.wav'));
    }
  }

  void _stopRingtonePreview() {
    _ringtonePreview?.stop();
    _ringtonePreview?.dispose();
    _ringtonePreview = null;
  }

  Future<void> _showRingtoneClipEditor(
      BuildContext context, WidgetRef ref, String filePath) async {
    showRingtoneClipEditor(context, filePath);
  }

  /// Parses the `{input: [...], output: [...]}` map the fork's native audio
  /// enumeration handlers return into the uniform record shape.
  static (List<_AudioDeviceInfo>, List<_AudioDeviceInfo>) _parseNativeDevices(
      Map<dynamic, dynamic> res) {
    List<_AudioDeviceInfo> parse(List<dynamic> raw) => raw
        .whereType<Map>()
        .map((m) => (
              id: (m['id'] as String?) ?? '',
              name: (m['name'] as String?) ?? '',
              isActive: m['isDefault'] == true || m['isDefault'] == 1,
            ))
        .where((d) => d.id.isNotEmpty)
        .toList();
    final ins = (res['input'] as List?) ?? const [];
    final outs = (res['output'] as List?) ?? const [];
    return (parse(ins), parse(outs));
  }

  /// Invokes one of the fork's native audio enumeration handlers (CoreAudio on
  /// macOS, libpulse on Linux) and parses the shared result shape.
  Future<(List<_AudioDeviceInfo>, List<_AudioDeviceInfo>)?>
      _invokeNativeAudioEnum(String method, String logLabel) async {
    try {
      const channel = MethodChannel('FlutterWebRTC.Method');
      final res = await channel.invokeMethod<Map<dynamic, dynamic>>(method);
      if (res == null) return null;
      final parsed = _parseNativeDevices(res);
      debugPrint('[HOLLOW] $logLabel enum: ${parsed.$1.length} inputs, '
          '${parsed.$2.length} outputs');
      return parsed;
    } catch (e) {
      debugPrint('[HOLLOW] $logLabel enumeration failed: $e');
      return null;
    }
  }

  /// macOS: the pinned WebRTC SDK returns empty input/output device lists, so
  /// enumeration goes through CoreAudio via the fork's `hollowMacAudioDevices`.
  /// A short getUserMedia first triggers the system microphone prompt.
  Future<(List<_AudioDeviceInfo>, List<_AudioDeviceInfo>)?>
      _enumerateMacAudio() async {
    try {
      final stream = await webrtc.navigator.mediaDevices
          .getUserMedia({'audio': true, 'video': false});
      for (final t in stream.getTracks()) {
        await t.stop();
      }
      await stream.dispose();
    } catch (e) {
      debugPrint('[HOLLOW] mic permission probe failed: $e');
    }

    return _invokeNativeAudioEnum('hollowMacAudioDevices', 'CoreAudio');
  }

  /// Windows audio enumeration via `win32audio`.
  Future<(List<_AudioDeviceInfo>, List<_AudioDeviceInfo>)?>
      _enumerateWindowsAudio() async {
    try {
      final inDevices =
          await win32audio.Audio.enumDevices(win32audio.AudioDeviceType.input);
      final inputs = (inDevices ?? [])
          .map((d) => (id: d.id, name: d.name, isActive: d.isActive))
          .toList();
      final outDevices =
          await win32audio.Audio.enumDevices(win32audio.AudioDeviceType.output);
      final outputs = (outDevices ?? [])
          .map((d) => (id: d.id, name: d.name, isActive: d.isActive))
          .toList();
      return (inputs, outputs);
    } catch (e) {
      debugPrint('[HOLLOW] win32audio enumeration failed: $e');
      return null;
    }
  }

  /// Auto-select the system active device if the user hasn't chosen one.
  void _autoSelectDefaults(
    List<_AudioDeviceInfo> inputs,
    List<_AudioDeviceInfo> outputs,
    List<webrtc.MediaDeviceInfo> cameras,
  ) {
    final savedInput = ref.read(audioInputDeviceProvider).valueOrNull;
    if (savedInput == null && inputs.isNotEmpty) {
      final active =
          inputs.firstWhere((d) => d.isActive, orElse: () => inputs.first);
      ref.read(audioInputDeviceProvider.notifier).setDevice(active.id);
    }
    final savedOutput = ref.read(audioOutputDeviceProvider).valueOrNull;
    if (savedOutput == null && outputs.isNotEmpty) {
      final active =
          outputs.firstWhere((d) => d.isActive, orElse: () => outputs.first);
      ref.read(audioOutputDeviceProvider.notifier).setDevice(active.id);
    }
    final savedCamera = ref.read(cameraDeviceProvider).valueOrNull;
    if (savedCamera == null && cameras.isNotEmpty) {
      ref.read(cameraDeviceProvider.notifier).setDevice(cameras.first.deviceId);
    }
  }

  Future<void> _loadDevices() async {
    try {
      List<_AudioDeviceInfo> inputs = [];
      List<_AudioDeviceInfo> outputs = [];
      List<webrtc.MediaDeviceInfo> cameras = [];
      var audioFailed = false;
      var cameraFailed = false;

      if (Platform.isMacOS) {
        final mac = await _enumerateMacAudio();
        if (mac != null) {
          inputs = mac.$1;
          outputs = mac.$2;
        } else {
          audioFailed = true;
        }
      }

      // Camera always comes from flutter_webrtc; only AUDIO needs the
      // per-platform enumerators below.
      try {
        final devices = await webrtc.navigator.mediaDevices.enumerateDevices();
        cameras = devices.where((d) => d.kind == 'videoinput').toList();
      } catch (e) {
        debugPrint('[HOLLOW] Device enumeration (webrtc) failed: $e');
        cameraFailed = true;
      }

      // Linux: the prebuilt libwebrtc AudioDeviceModule reports 0 audio devices
      // on pipewire-pulse (it falls back to AudioDeviceDummy) even though the
      // camera enumerates fine, so audio comes from libpulse via our fork.
      if (Platform.isLinux) {
        final linux = await _invokeNativeAudioEnum(
            'hollowLinuxAudioDevices', 'libpulse');
        if (linux != null) {
          inputs = linux.$1;
          outputs = linux.$2;
        } else {
          audioFailed = true;
        }
      }

      if (Platform.isWindows) {
        final win = await _enumerateWindowsAudio();
        if (win != null) {
          inputs = win.$1;
          outputs = win.$2;
        } else {
          audioFailed = true;
        }
      }

      if (!mounted) return;
      setState(() {
        _audioInputs = inputs;
        _audioOutputs = outputs;
        _cameras = cameras;
        _audioListFailed = audioFailed;
        _cameraListFailed = cameraFailed;
        _noCamera = !cameraFailed && cameras.isEmpty;
        _loading = false;
      });

      _autoSelectDefaults(inputs, outputs, cameras);
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _audioListFailed = true;
        _cameraListFailed = true;
        _noCamera = false;
        _loading = false;
      });
    }
  }

  /// Record-raw / render-offline / A-B review mic test (issue #40).
  ///
  /// Deliberately NO WebRTC session: a loopback peer connection ran the APM at
  /// session-dependent shapes that never matched a real call. The raw 48 kHz
  /// mono take is rendered through a fresh instance of the same native chain
  /// calls use (`hollowRenderVoiceWav`).
  void _reloadDevices() {
    setState(() => _loading = true);
    _loadDevices();
  }

  @override
  Widget build(BuildContext context) {
    final touch = SettingsDensity.touchOf(context);

    // A call takes the mic: a running microphone test stops at once.
    ref.listen(callProvider.select((c) => c.status != CallStatus.idle),
        (_, inCall) {
      if (inCall) _micTest.cancelForCall();
    });
    ref.listen(voiceChannelProvider.select((v) => v.currentChannelId != null),
        (_, inRoom) {
      if (inRoom) _micTest.cancelForCall();
    });
    // A held mic-test take is rendered again with the new settings, from
    // this page or from Customize.
    ref.listen(voiceChainSettingsProvider, (prev, next) {
      if (prev?.valueOrNull != next.valueOrNull) _micTest.settingsChanged();
    });
    final chainState = ref.watch(voiceChainSettingsProvider);
    final inputDeviceId = ref.watch(audioInputDeviceProvider).valueOrNull;
    final chain = chainState.valueOrNull ?? VoiceChainSettings.defaults;
    final releaseState = _isDesktop ? ref.watch(pttReleaseDelayProvider) : null;
    final releaseMs = releaseState?.valueOrNull ?? kPttReleaseDefaultMs;
    final isPtt = _isDesktop &&
        (ref.watch(voiceInputModeProvider).valueOrNull ??
                kVoiceInputActivity) ==
            kVoiceInputPtt;

    // Keyed on the load so a fold built from the placeholder defaults is
    // rebuilt once the stored values arrive.
    final advancedLoaded =
        chainState.hasValue && (releaseState?.hasValue ?? true);
    final advancedChanged = chain.preset != VoicePreset.defaults ||
        releaseMs != kPttReleaseDefaultMs;

    return SettingsPage(
      title: 'Audio & video',
      children: [
        if (_isDesktop)
          SettingsSection(
            title: 'Microphone',
            children: [
              _buildMicrophoneRow(touch),
              MicTestRow(controller: _micTest),
              MicTestPanel(controller: _micTest),
            ],
          ),
        SettingsSection(
          title: 'Voice',
          children: [
            SettingsSwitchRow(
              title: 'Noise suppression',
              subtitle: 'Removes keyboard, fan and room noise from your mic.',
              value: chain.ns.on,
              onChanged: (v) => _editChain(
                  (s) => s.copyWith(ns: s.ns.copyWith(on: v))),
            ),
            SettingsSwitchRow(
              title: 'Voice enhancement',
              subtitle: 'Gentle compression for a clear, even voice.',
              value: chain.enhancementOn,
              onChanged: (v) => _editChain((s) => s.withEnhancement(v)),
            ),
            SettingsSwitchRow(
              title: 'Automatic level',
              subtitle: 'Keeps your level steady, whatever mic you use.',
              value: chain.leveler.on,
              onChanged: (v) => _editChain(
                  (s) => s.copyWith(leveler: s.leveler.copyWith(on: v))),
            ),
            if (!chain.leveler.on)
              SettingsSliderRow(
                title: 'Gain',
                subtitle: 'Turns your mic up or down before processing.',
                value: chain.gainDb,
                min: VoiceRanges.gainDb.min,
                max: VoiceRanges.gainDb.max,
                divisions: 80,
                valueLabel: _gainLabel(chain.gainDb),
                onChanged: (v) =>
                    _editChain((s) => s.copyWith(gainDb: v), persist: false),
                onChangeEnd: (v) => _editChain((s) => s.copyWith(gainDb: v)),
              ),
            // Only the bar follows the test; the page never rebuilds for it.
            ListenableBuilder(
              listenable: _micTest,
              builder: (context, _) => InputThresholdRows(
                micBusy: _micTest.busy,
                inputDeviceId: inputDeviceId,
              ),
            ),
          ],
        ),
        SettingsSection(
          title: _isDesktop ? 'Speaker and camera' : 'Calls',
          children: [
            if (_isDesktop) _buildSpeakerRow(touch),
            if (_isDesktop) _buildCameraRow(touch),
            if (!_noCamera) ...const [
              CameraQualityRows(),
              CameraBlurRow(),
              CameraCheckRow(),
            ],
            if (ref.watch(hasEarpieceProvider).valueOrNull ?? false)
              const StartCallsOnSpeakerRow(),
            SettingsChoiceRow<AudioQualityPreset>(
              title: 'Call quality',
              subtitle: _qualityLine(ref.watch(audioQualityProvider).valueOrNull ??
                  AudioQualityPreset.voice),
              value: ref.watch(audioQualityProvider).valueOrNull ??
                  AudioQualityPreset.voice,
              options: [
                for (final p in AudioQualityPreset.values) (p, p.label),
              ],
              onChanged: (p) =>
                  ref.read(audioQualityProvider.notifier).setPreset(p),
            ),
          ],
        ),
        if (_isDesktop) _buildTalkingSection(isPtt),
        const SettingsSection(
          title: 'Voice rooms',
          children: [VoiceSwitchPromptRow(), AfkMoveRow()],
        ),
        SettingsSection(
          title: 'Sounds',
          children: [
            _buildRingtoneRow(touch),
            _buildSoundEffectsRow(touch),
          ],
        ),
        SettingsAdvanced(
          key: ValueKey('audio-advanced-$advancedLoaded'),
          initiallyOpen: advancedChanged,
          children: [
            SettingsRow(
              title: 'Voice processing',
              subtitle: voicePresetLine(chain.preset),
              trailing: HollowButton.outline(
                compact: !touch,
                touch: touch,
                onPressed: () => openVoiceProcessing(context,
                    micTest: _isDesktop ? _micTest : null),
                child: const Text('Customize'),
              ),
            ),
            if (_isDesktop)
              SettingsSliderRow(
                title: 'Push-to-talk release',
                subtitle: isPtt
                    ? 'How long the mic stays open after you let go'
                    : 'Only used with push to talk',
                value: releaseMs.toDouble(),
                min: 0,
                max: 1000,
                divisions: 20,
                valueLabel: '$releaseMs ms',
                onChanged: isPtt
                    ? (v) => ref
                        .read(pttReleaseDelayProvider.notifier)
                        .setDelay(v.round())
                    : null,
              ),
          ],
        ),
      ],
    );
  }

  void _editChain(VoiceChainSettings Function(VoiceChainSettings) change,
      {bool persist = true}) {
    final f = ref
        .read(voiceChainSettingsProvider.notifier)
        .edit(change, persist: persist);
    f.catchError((_) {
      if (!mounted || !persist) return;
      HollowToast.show(context, "Couldn't save the voice settings.",
          type: HollowToastType.error);
    });
  }

  static String _gainLabel(double db) {
    final r = double.parse(db.toStringAsFixed(1));
    return r == 0 ? '0 dB' : '${r > 0 ? '+' : ''}${r.toStringAsFixed(1)} dB';
  }

  Widget _buildTalkingSection(bool isPtt) {
    final pttBind = ref.watch(pttKeybindProvider).valueOrNull ?? 'ctrl+space';
    return SettingsSection(
      title: 'Talking',
      children: [
        SettingsChoiceRow<String>(
          title: 'Send my voice',
          subtitle: isPtt
              ? 'Only while you hold the key'
              : 'Whenever the mic hears you speak',
          value: isPtt ? kVoiceInputPtt : kVoiceInputActivity,
          options: const [
            (kVoiceInputActivity, 'When I talk'),
            (kVoiceInputPtt, 'While I hold a key'),
          ],
          onChanged: (m) =>
              ref.read(voiceInputModeProvider.notifier).setMode(m),
        ),
        if (isPtt)
          SettingsRow(
            title: 'Push-to-talk key',
            subtitleWidget: Wrap(
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                const Text('Mute and deafen keys live in '),
                HollowTextLink(
                  'Shortcuts',
                  onTap: () => ref
                      .read(settingsCategoryProvider.notifier)
                      .state = SettingsCategory.shortcuts,
                ),
              ],
            ),
            trailing: KeybindCaptureField(
              serialized: pttBind,
              onChanged: (v) =>
                  ref.read(pttKeybindProvider.notifier).setBinding(v),
              semanticLabel: 'Set push-to-talk key',
            ),
          ),
      ],
    );
  }

  /// A device picker on the trailing edge; full width under the title on a
  /// phone.
  Widget _deviceControl(bool touch, Widget field, {Widget? before}) {
    if (touch) {
      return Row(
        children: [
          if (before != null) ...[
            before,
            const SizedBox(width: HollowSpacing.xs),
          ],
          Expanded(child: field),
        ],
      );
    }
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        if (before != null) ...[
          before,
          const SizedBox(width: HollowSpacing.xs),
        ],
        SizedBox(width: _kDeviceFieldWidth, child: field),
      ],
    );
  }

  static String _deviceName(String name, String id, String fallback) =>
      name.isNotEmpty
          ? name
          : '$fallback ${id.substring(0, id.length.clamp(0, 8))}';

  Widget _buildMicrophoneRow(bool touch) {
    final selectedInput = ref.watch(audioInputDeviceProvider).valueOrNull;
    return SettingsRow(
      title: 'Microphone',
      subtitle: _loading
          ? 'Looking for devices'
          : _audioListFailed
              ? _kListFailed
              : _audioInputs.isEmpty
                  ? 'No microphone found'
                  : null,
      wideTrailing: true,
      trailing: _deviceControl(
        touch,
        _buildDropdown(
          items: [
            for (final d in _audioInputs)
              DropdownMenuItem<String?>(
                value: d.id,
                child: Text(
                  _deviceName(d.name, d.id, 'Device'),
                  overflow: TextOverflow.ellipsis,
                ),
              ),
          ],
          selectedValue: _resolveInputValue(selectedInput),
          onChanged: (deviceId) {
            if (deviceId != null) {
              ref.read(audioInputDeviceProvider.notifier).setDevice(deviceId);
            }
          },
        ),
        before: _reloadButton(touch),
      ),
    );
  }

  /// The retry for every device row: the microphone's always, the others'
  /// only when their list failed.
  Widget _reloadButton(bool touch) => HollowIconButton(
        icon: LucideIcons.refreshCw,
        label: 'Look for devices again',
        size: touch ? 44 : 32,
        onPressed: _loading ? null : _reloadDevices,
      );

  Widget _buildSpeakerRow(bool touch) {
    final selectedOutput = ref.watch(audioOutputDeviceProvider).valueOrNull;
    return SettingsRow(
      title: 'Speaker',
      subtitle: _loading
          ? null
          : _audioListFailed
              ? _kListFailed
              : _audioOutputs.isEmpty
                  ? 'No speaker found'
                  : null,
      wideTrailing: true,
      trailing: _deviceControl(
        touch,
        _buildDropdown(
          items: [
            for (final d in _audioOutputs)
              DropdownMenuItem<String?>(
                value: d.id,
                child: Text(
                  _deviceName(d.name, d.id, 'Device'),
                  overflow: TextOverflow.ellipsis,
                ),
              ),
          ],
          selectedValue: _resolveOutputValue(selectedOutput),
          onChanged: (deviceId) {
            if (deviceId != null) {
              ref.read(audioOutputDeviceProvider.notifier).setDevice(deviceId);
              webrtc.Helper.selectAudioOutput(deviceId).catchError((e) {
                debugPrint('[HOLLOW] selectAudioOutput failed: $e');
              });
            }
          },
        ),
        before: _audioListFailed ? _reloadButton(touch) : null,
      ),
    );
  }

  Widget _buildCameraRow(bool touch) {
    final selectedCamera = ref.watch(cameraDeviceProvider).valueOrNull;
    return SettingsRow(
      title: 'Camera',
      subtitle: _loading
          ? null
          : _cameraListFailed
              ? _kListFailed
              : _cameras.isEmpty
                  ? 'No camera found'
                  : null,
      wideTrailing: true,
      trailing: _deviceControl(
        touch,
        _buildDropdown(
          items: [
            for (final d in _cameras)
              DropdownMenuItem<String?>(
                value: d.deviceId,
                child: Text(
                  _deviceName(d.label, d.deviceId, 'Camera'),
                  overflow: TextOverflow.ellipsis,
                ),
              ),
          ],
          selectedValue: _resolveCameraValue(selectedCamera),
          onChanged: (deviceId) {
            if (deviceId != null) {
              ref.read(cameraDeviceProvider.notifier).setDevice(deviceId);
            }
          },
        ),
        before: _cameraListFailed ? _reloadButton(touch) : null,
      ),
    );
  }

  /// The row stays put; the later steps of the test open under it.
  /// A small volume slider and its readout, for a row whose main control is
  /// something else.
  Widget _compactVolume({
    required bool touch,
    required String semanticLabel,
    required double value,
    required ValueChanged<double>? onChanged,
    ValueChanged<double>? onChangeStart,
    ValueChanged<double>? onChangeEnd,
  }) {
    final hollow = HollowTheme.of(context);
    final slider = Semantics(
      label: semanticLabel,
      child: HollowSlider(
        value: value.clamp(0.0, 1.0),
        onChanged: onChanged,
        onChangeStart: onChangeStart,
        onChangeEnd: onChangeEnd,
      ),
    );
    final readout = SizedBox(
      width: _kCompactReadoutWidth,
      child: Text(
        '${(value * 100).round()}%',
        textAlign: TextAlign.right,
        style: HollowTypography.monoSmall.copyWith(
          color: hollow.textSecondary,
          fontFeatures: const [FontFeature.tabularFigures()],
        ),
      ),
    );
    if (touch) {
      return Row(children: [Expanded(child: slider), readout]);
    }
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        SizedBox(width: _kCompactSliderWidth, child: slider),
        readout,
      ],
    );
  }

  Widget _buildRingtoneRow(bool touch) {
    final ringtonePath = ref.watch(ringtonePathProvider).valueOrNull;
    final fileName = ringtonePath?.split(RegExp(r'[\\/]')).last;
    final volume = ref.watch(ringtoneVolumeProvider).valueOrNull ?? 0.5;

    final buttons = <Widget>[
      HollowButton.ghost(
        onPressed: _pickRingtoneFile,
        compact: true,
        child: const Text('Change'),
      ),
      if (ringtonePath != null) ...[
        HollowButton.ghost(
          onPressed: () => _showRingtoneClipEditor(context, ref, ringtonePath),
          compact: true,
          child: const Text('Trim'),
        ),
        HollowIconButton(
          icon: LucideIcons.x,
          label: 'Remove ringtone',
          size: touch ? 44 : 32,
          onPressed: () =>
              ref.read(ringtonePathProvider.notifier).setPath(null),
        ),
      ],
    ];
    final volumeControl = _compactVolume(
      touch: touch,
      semanticLabel: 'Ringtone volume',
      value: volume,
      onChangeStart: (v) => _startRingtonePreview(v),
      onChanged: (v) {
        ref.read(ringtoneVolumeProvider.notifier).setVolume(v);
        _ringtonePreview?.setVolume(v);
      },
      onChangeEnd: (_) => _stopRingtonePreview(),
    );

    return SettingsRow(
      title: 'Ringtone',
      subtitle: fileName ?? 'Default ringtone',
      wideTrailing: true,
      trailing: touch
          ? Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              mainAxisSize: MainAxisSize.min,
              children: [
                Wrap(
                  spacing: HollowSpacing.sm,
                  runSpacing: HollowSpacing.sm,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: buttons,
                ),
                const SizedBox(height: HollowSpacing.sm),
                volumeControl,
              ],
            )
          : Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                for (var i = 0; i < buttons.length; i++) ...[
                  if (i > 0) const SizedBox(width: HollowSpacing.sm),
                  buttons[i],
                ],
                const SizedBox(width: HollowSpacing.lg),
                volumeControl,
              ],
            ),
    );
  }

  Widget _buildSoundEffectsRow(bool touch) {
    final enabled = ref.watch(soundEffectsEnabledProvider);
    final volume = ref.watch(soundEffectsVolumeProvider);
    final volumeControl = _compactVolume(
      touch: touch,
      semanticLabel: 'Sound effects volume',
      value: volume,
      onChanged: enabled
          ? (v) => ref.read(soundEffectsVolumeProvider.notifier).setVolume(v)
          : null,
      // Preview on release only; a sound per drag frame is a machine-gun.
      onChangeEnd: enabled
          ? (_) => SoundService.instance.play(HollowSound.joinVoice)
          : null,
    );
    final toggle = HollowToggle(
      value: enabled,
      semanticLabel: 'Sound effects',
      onChanged: (v) {
        ref.read(soundEffectsEnabledProvider.notifier).setEnabled(v);
        // Confirm the new setting with the sound it just enabled.
        if (v) SoundService.instance.play(HollowSound.notification);
      },
    );
    return SettingsRow(
      title: 'Sound effects',
      subtitle: 'Joins, leaves, mute and notifications',
      wideTrailing: true,
      trailing: Row(
        mainAxisSize: touch ? MainAxisSize.max : MainAxisSize.min,
        children: [
          if (touch) Expanded(child: volumeControl) else volumeControl,
          const SizedBox(width: HollowSpacing.lg),
          toggle,
        ],
      ),
    );
  }

  Future<void> _pickRingtoneFile() async {
    final pick = await PickedCopies.pickImport(ImportKind.ringtone,
        dialogTitle: 'Select ringtone');
    if (pick != null && pick.wrongKind) {
      if (mounted) {
        HollowToast.show(context, ImportKind.ringtone.wrongFile,
            type: HollowToastType.error);
      }
      return;
    }
    if (pick != null && pick.path != null) {
      // A phone's pick is the picker's copy, which the next launch would sweep.
      final path = await PickedCopies.keepRingtone(pick.file!);
      if (path == null) {
        if (mounted) {
          HollowToast.show(context,
              'That file is too big for a ringtone. Pick one under 50 MB.',
              type: HollowToastType.error);
        }
        return;
      }
      if (!mounted) return unawaited(PickedCopies.forget([path]));
      ref.read(ringtonePathProvider.notifier).setPath(path);
      ref.read(ringtoneStartProvider.notifier).setStart(0.0);
      ref.read(ringtoneEndProvider.notifier).setEnd(30.0);
      // Cached now so the trim dialog opens instantly.
      final probe = AudioPlayer();
      setRingtoneSource(probe, path).then((_) async {
        final dur = await probe.getDuration();
        await probe.dispose();
        if (dur != null && dur.inMilliseconds > 0) {
          final secs = dur.inMilliseconds / 1000.0;
          ref.read(ringtoneDurationProvider.notifier).setDuration(secs);
          ref.read(ringtoneEndProvider.notifier).setEnd(secs.clamp(0, 30));
        }
      });
    }
  }

  String? _resolveInputValue(String? savedId) {
    if (savedId == null || _audioInputs.isEmpty) return null;
    if (_audioInputs.any((d) => d.id == savedId)) return savedId;
    final active = _audioInputs.where((d) => d.isActive);
    return active.isNotEmpty ? active.first.id : _audioInputs.first.id;
  }

  String? _resolveOutputValue(String? savedId) {
    if (savedId == null || _audioOutputs.isEmpty) return null;
    if (_audioOutputs.any((d) => d.id == savedId)) return savedId;
    final active = _audioOutputs.where((d) => d.isActive);
    return active.isNotEmpty ? active.first.id : _audioOutputs.first.id;
  }

  String? _resolveCameraValue(String? savedId) {
    if (savedId == null || _cameras.isEmpty) return null;
    if (_cameras.any((d) => d.deviceId == savedId)) return savedId;
    return _cameras.first.deviceId;
  }

  Widget _buildDropdown({
    required List<DropdownMenuItem<String?>> items,
    required String? selectedValue,
    required void Function(String?) onChanged,
  }) {
    final hollow = HollowTheme.of(context);
    return Container(
      constraints: const BoxConstraints(minHeight: 32),
      padding: const EdgeInsets.symmetric(horizontal: HollowSpacing.sm),
      decoration: BoxDecoration(
        color: hollow.elevated,
        borderRadius: BorderRadius.circular(hollow.radiusMd),
        border: Border.all(color: hollow.border),
      ),
      child: DropdownButtonHideUnderline(
        child: DropdownButton<String?>(
          value: selectedValue,
          isExpanded: true,
          dropdownColor: hollow.overlay,
          style: HollowTypography.bodySmall.copyWith(
            color: hollow.textPrimary,
          ),
          icon: Icon(LucideIcons.chevronDown,
              size: 14, color: hollow.textSecondary),
          items: items,
          onChanged: onChanged,
        ),
      ),
    );
  }
}

/// What each call quality sends, so the choice is more than a name.
String _qualityLine(AudioQualityPreset p) => switch (p) {
      AudioQualityPreset.voice => '96 kbps mono. Clear speech, light on data.',
      AudioQualityPreset.music =>
        '128 kbps stereo. For playing music or instruments into a call.',
      AudioQualityPreset.hifi =>
        '256 kbps stereo. Close to lossless, uses the most data.',
    };
