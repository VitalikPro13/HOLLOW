import 'dart:async';
import 'dart:io';
import 'dart:math' as math;

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart' as webrtc;
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/mic_level_capture.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

/// The input threshold (#160): the switch, and while it is on, the line to
/// set over a live bar of the mic's level.
///
/// During a call the bar reads the level the gate judges, from the call's own
/// capture processor, and never opens a second handle (macOS would flip a
/// headset to its call profile). Outside a call a computer opens the raw
/// device through [overlayMic], only while these rows are seen, the switch is
/// on and the app is in front and unlocked; that reading skips the call's
/// echo canceller, so it can sit a few dB away. A phone never opens it: the
/// recorder would take the audio session and focus from other apps, so its
/// bar shows only in a call.
class InputThresholdRows extends ConsumerStatefulWidget {
  /// Another use of the microphone on this page (the microphone test).
  final bool micBusy;

  /// The microphone picked in Settings, for the bar outside a call.
  final String? inputDeviceId;

  const InputThresholdRows({
    super.key,
    this.micBusy = false,
    this.inputDeviceId,
  });

  /// Reads the call's capture processor. Swappable in tests.
  @visibleForTesting
  static Future<Map<String, dynamic>> Function() readCaptureLevel =
      webrtc.Helper.getCaptureLevel;

  /// Whether this device is a phone. Swappable in tests.
  @visibleForTesting
  static bool Function() onPhone = debugOnPhoneDefault;

  @visibleForTesting
  static bool debugOnPhoneDefault() => Platform.isAndroid || Platform.isIOS;

  /// What a phone's bar says outside a call, where it shows nothing.
  static const String phoneIdleLine =
      "Your mic level shows here while you're in a call.";

  @override
  ConsumerState<InputThresholdRows> createState() => _InputThresholdRowsState();
}

/// How fast the bar falls once the voice stops: the capture processor's own
/// peak-hold decay, so the bar moves alike in and out of a call.
const double _kDecayDbPerSecond = 40;

/// How often the bar asks the call's processor during a call.
const Duration _kCallPoll = Duration(milliseconds: 50);

class _InputThresholdRowsState extends ConsumerState<InputThresholdRows>
    with WidgetsBindingObserver {
  /// The bar, 0 to 1 along the threshold's range.
  final ValueNotifier<double> _level = ValueNotifier(0);

  Timer? _poll;
  bool _meterOn = false;
  bool _failed = false;
  late bool _foreground;
  bool _onstage = true;
  double _heldDb = MicLevelCapture.silenceDb;
  DateTime? _heldAt;
  double? _lastCallDb;

  /// Bumped by every stop, so a level from a meter being closed is dropped.
  int _generation = 0;

  @override
  void initState() {
    super.initState();
    final life = WidgetsBinding.instance.lifecycleState;
    _foreground = life == null || life == AppLifecycleState.resumed;
    WidgetsBinding.instance.addObserver(this);
    overlayMic.holdsChanged.addListener(_sync);
    WidgetsBinding.instance.addPostFrameCallback((_) => _sync());
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    // A page or the lock cover over Settings turns its tickers off.
    final onstage = TickerMode.valuesOf(context).enabled;
    if (onstage == _onstage) return;
    _onstage = onstage;
    _sync();
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    overlayMic.holdsChanged.removeListener(_sync);
    _stop();
    _level.dispose();
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    final front = state == AppLifecycleState.resumed;
    if (front == _foreground) return;
    _foreground = front;
    _sync();
  }

  @override
  void didUpdateWidget(InputThresholdRows old) {
    super.didUpdateWidget(old);
    if (old.micBusy != widget.micBusy ||
        old.inputDeviceId != widget.inputDeviceId) {
      if (old.inputDeviceId != widget.inputDeviceId) _stop();
      _sync();
    }
  }

  bool get _inCall =>
      ref.read(callProvider).status != CallStatus.idle ||
      ref.read(voiceChannelProvider).currentChannelId != null;

  bool get _callMuted {
    final call = ref.read(callProvider);
    if (call.status != CallStatus.idle) return call.isMuted || call.isDeafened;
    final room = ref.read(voiceChannelProvider);
    return room.isMuted || room.isDeafened;
  }

  bool get _wanted =>
      mounted &&
      _foreground &&
      _onstage &&
      !ref.read(appLockedProvider) &&
      (ref.read(inputThresholdEnabledProvider).valueOrNull ?? false);

  /// Something other than this bar holds the microphone (a call starting,
  /// the microphone test, a voice message).
  static bool get _micHeldElsewhere =>
      overlayMic.holds.any((h) => h != OverlayMicHold.thresholdMeter);

  /// Starts, stops or switches the bar's source to fit the moment.
  void _sync() {
    if (!_wanted) {
      _stop();
      return;
    }
    if (_inCall) {
      _closeCapture();
      _poll ??= Timer.periodic(_kCallPoll, (_) => _readCall());
      return;
    }
    _poll?.cancel();
    _poll = null;
    _lastCallDb = null;
    if (InputThresholdRows.onPhone() ||
        widget.micBusy ||
        _micHeldElsewhere) {
      _closeCapture();
      _level.value = 0;
      return;
    }
    if (!_meterOn) unawaited(_openCapture());
  }

  void _stop() {
    _poll?.cancel();
    _poll = null;
    _closeCapture();
    _level.value = 0;
    _heldDb = MicLevelCapture.silenceDb;
    _heldAt = null;
    _lastCallDb = null;
  }

  void _closeCapture() {
    _generation++;
    if (!_meterOn) return;
    _meterOn = false;
    unawaited(overlayMic.closeMeter().catchError((_) {}));
  }

  Future<void> _openCapture() async {
    final generation = ++_generation;
    _meterOn = true;
    try {
      final opened = await overlayMic.openMeter(
        deviceId: widget.inputDeviceId,
        onLevel: (db) {
          if (generation == _generation && mounted) _show(db);
        },
      );
      if (!mounted || generation != _generation) return;
      if (!opened) {
        // Something took the mic first; its release brings the bar back.
        _meterOn = false;
        return;
      }
      if (_failed) setState(() => _failed = false);
    } catch (_) {
      if (!mounted || generation != _generation) return;
      _meterOn = false;
      setState(() => _failed = true);
    }
  }

  Future<void> _readCall() async {
    if (_callMuted) {
      _lastCallDb = null;
      _heldDb = MicLevelCapture.silenceDb;
      _level.value = 0;
      return;
    }
    final Map<String, dynamic> level;
    try {
      level = await InputThresholdRows.readCaptureLevel();
    } catch (_) {
      return;
    }
    if (_poll == null || !mounted) return;
    final db = (level['inputDb'] as num?)?.toDouble();
    if (db == null) return;
    final previous = _lastCallDb;
    _lastCallDb = db;
    if (db == previous) {
      // The processor's peak-hold moves every frame it runs, so a reading
      // that stays put means the capture stopped: let the bar fall.
      _heldDb = math.max(
          MicLevelCapture.silenceDb,
          _heldDb -
              _kDecayDbPerSecond *
                  _kCallPoll.inMicroseconds /
                  Duration.microsecondsPerSecond);
    } else {
      _heldDb = db;
    }
    _level.value = _fraction(_heldDb);
  }

  /// A chunk's level into the bar, with the processor's fall-off so a word
  /// does not flicker between chunks.
  void _show(double db) {
    final now = DateTime.now();
    final at = _heldAt;
    var held = at == null
        ? MicLevelCapture.silenceDb
        : _heldDb -
            _kDecayDbPerSecond *
                now.difference(at).inMicroseconds /
                Duration.microsecondsPerSecond;
    if (db > held) held = db;
    _heldDb = held;
    _heldAt = now;
    _level.value = _fraction(held);
  }

  static double _fraction(double db) =>
      ((db - kInputThresholdMinDb) / (kInputThresholdMaxDb - kInputThresholdMinDb))
          .clamp(0.0, 1.0)
          .toDouble();

  @override
  Widget build(BuildContext context) {
    final on = ref.watch(inputThresholdEnabledProvider).valueOrNull ?? false;
    final db = ref.watch(inputThresholdDbProvider).valueOrNull ??
        kInputThresholdDefaultDb;
    // A call starting or ending moves the bar to the other source.
    ref.listen(callProvider.select((c) => c.status != CallStatus.idle),
        (_, _) => _sync());
    ref.listen(voiceChannelProvider.select((v) => v.currentChannelId != null),
        (_, _) => _sync());
    ref.listen(inputThresholdEnabledProvider, (_, _) => _sync());
    ref.listen(appLockedProvider, (_, _) => _sync());
    final inCall =
        ref.watch(callProvider.select((c) => c.status != CallStatus.idle)) ||
            ref.watch(voiceChannelProvider
                .select((v) => v.currentChannelId != null));
    final phoneIdle = InputThresholdRows.onPhone() && !inCall;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        SettingsSwitchRow(
          title: 'Input threshold',
          subtitle: "Sends your mic only when it's louder than a level "
              'you set. Off, it sends everything it hears.',
          value: on,
          onChanged: (v) =>
              ref.read(inputThresholdEnabledProvider.notifier).setEnabled(v),
        ),
        if (on)
          SettingsSliderRow(
            title: 'Threshold',
            subtitle: phoneIdle
                ? InputThresholdRows.phoneIdleLine
                : inCall
                    ? 'Talk as you normally do, then set the line just above '
                        "where the bar rests when you're quiet."
                    : _failed
                        ? "Couldn't open your microphone to show its level."
                        // Outside a call the bar reads the raw device, which
                        // skips the call's echo canceller.
                        : 'Talk as you normally do, then set the line just '
                            "above where the bar rests when you're quiet. "
                            'During a call the bar can read a little '
                            'differently, and the threshold goes by that '
                            'reading.',
            value: db,
            min: kInputThresholdMinDb,
            max: kInputThresholdMaxDb,
            divisions: (kInputThresholdMaxDb - kInputThresholdMinDb).round(),
            valueLabel: '${db.round()} dB',
            meter: _level,
            onChanged: (v) => ref
                .read(inputThresholdDbProvider.notifier)
                .setThreshold(v, persist: false),
            onChangeEnd: (v) =>
                ref.read(inputThresholdDbProvider.notifier).setThreshold(v),
          ),
      ],
    );
  }
}
