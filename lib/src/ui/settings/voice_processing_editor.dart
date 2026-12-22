import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart' as webrtc;
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/mic_level_capture.dart';
import 'package:hollow/src/core/voice/voice_live_stats.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_progress_bar.dart';
import 'package:hollow/src/ui/components/hollow_section_header.dart';
import 'package:hollow/src/ui/components/hollow_slider.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/voice_mic_test.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Voice processing > Customize: every stage of the call voice chain with its
/// switch, its settings and, while the chain runs, its live readout. A dialog
/// on desktop, a page on a phone.
void openVoiceProcessing(BuildContext context, {MicTestController? micTest}) {
  if (SettingsDensity.touchOf(context)) {
    Navigator.of(context).push(hollowMobileRoute(
      builder: (_) => VoiceProcessingPage(micTest: micTest),
    ));
    return;
  }
  showHollowDialog<void>(
    context: context,
    builder: (_) => VoiceProcessingDialog(micTest: micTest),
  );
}

/// What the simple view says about the current values.
String voicePresetLine(VoicePreset p) => switch (p) {
      VoicePreset.custom => 'Using your own settings',
      _ => 'Using the ${p.label} preset',
    };

/// The preset row's explanation of each preset.
String _presetMeaning(VoicePreset p) => switch (p) {
      VoicePreset.defaults => 'Tuned for most mics and rooms.',
      VoicePreset.natural =>
        'Noise suppression and a steady level, with no EQ and less compression.',
      VoicePreset.broadcast =>
        'Firmer compression and a gentle EQ for an even, radio-style voice.',
      VoicePreset.custom => 'Your own settings. Pick a preset to start over.',
    };

Future<void> _guard(BuildContext context, Future<void> Function() action) async {
  try {
    await action();
  } catch (_) {
    if (!context.mounted) return;
    HollowToast.show(context, "Couldn't save the voice settings.",
        type: HollowToastType.error);
  }
}

class VoiceProcessingDialog extends ConsumerWidget {
  final MicTestController? micTest;
  const VoiceProcessingDialog({super.key, this.micTest});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final atDefault = ref.watch(voiceChainSettingsProvider.select((s) =>
        s.valueOrNull?.sameStages(VoiceChainSettings.defaults) ?? true));
    return HollowDialog(
      title: 'Voice processing',
      width: 640,
      maxWidth: 640,
      content: VoiceProcessingEditor(micTest: micTest),
      leadingActions: [
        HollowButton.ghost(
          onPressed: atDefault
              ? null
              : () => _guard(context,
                  () => ref.read(voiceChainSettingsProvider.notifier).reset()),
          child: const Text('Reset'),
        ),
      ],
      actions: [
        HollowButton.filled(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Done'),
        ),
      ],
    );
  }
}

class VoiceProcessingPage extends ConsumerWidget {
  final MicTestController? micTest;
  const VoiceProcessingPage({super.key, this.micTest});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final atDefault = ref.watch(voiceChainSettingsProvider.select((s) =>
        s.valueOrNull?.sameStages(VoiceChainSettings.defaults) ?? true));
    return MobileSettingsSubPage(
      title: 'Voice processing',
      actions: HollowButton.ghost(
        touch: true,
        onPressed: atDefault
            ? null
            : () => _guard(context,
                () => ref.read(voiceChainSettingsProvider.notifier).reset()),
        child: const Text('Reset'),
      ),
      child: SettingsDensity(
        touch: true,
        child: SingleChildScrollView(
          padding: const EdgeInsets.fromLTRB(HollowSpacing.lg, HollowSpacing.lg,
              HollowSpacing.lg, HollowSpacing.xl),
          child: VoiceProcessingEditor(micTest: micTest),
        ),
      ),
    );
  }
}

/// The editor body, shared by the dialog and the page.
class VoiceProcessingEditor extends ConsumerStatefulWidget {
  /// The page's microphone test; null where there is none (phones).
  final MicTestController? micTest;

  const VoiceProcessingEditor({super.key, this.micTest});

  /// Reads the capture processor. Swappable in tests.
  @visibleForTesting
  static Future<Map<String, dynamic>> Function() readCaptureLevel =
      webrtc.Helper.getCaptureLevel;

  /// How often the readouts ask the capture processor.
  static const Duration pollInterval = Duration(milliseconds: 150);

  @override
  ConsumerState<VoiceProcessingEditor> createState() =>
      _VoiceProcessingEditorState();
}

class _VoiceProcessingEditorState extends ConsumerState<VoiceProcessingEditor> {
  Timer? _poll;
  bool _polling = false;
  VoiceLiveStats? _stats;
  int? _lastFrames;

  /// The chain's frame count moved since the last reading: it is running.
  bool _live = false;

  @override
  void initState() {
    super.initState();
    _poll = Timer.periodic(VoiceProcessingEditor.pollInterval, (_) => _read());
    _read();
  }

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }

  Future<void> _read() async {
    if (_polling) return;
    _polling = true;
    try {
      final level = await VoiceProcessingEditor.readCaptureLevel()
          .timeout(const Duration(seconds: 1));
      if (!mounted) return;
      final stats = VoiceLiveStats.fromCaptureLevel(level);
      final frames = stats?.frames;
      final live = frames != null && _lastFrames != null && frames > _lastFrames!;
      _lastFrames = frames;
      if (live || live != _live) {
        setState(() {
          _stats = live ? stats : null;
          _live = live;
        });
      }
    } catch (_) {
      // A missing plugin or a slow answer shows no readouts.
    } finally {
      _polling = false;
    }
  }

  VoiceChainSettingsNotifier get _n =>
      ref.read(voiceChainSettingsProvider.notifier);

  void _edit(VoiceChainSettings Function(VoiceChainSettings) change,
      {bool persist = true}) {
    final f = _n.edit(change, persist: persist);
    if (persist) {
      unawaited(_guard(context, () => f));
    } else {
      f.catchError((_) {});
    }
  }

  @override
  Widget build(BuildContext context) {
    final s = ref.watch(voiceChainSettingsProvider).valueOrNull ??
        VoiceChainSettings.defaults;
    final inCall =
        ref.watch(callProvider.select((c) => c.status != CallStatus.idle)) ||
            ref.watch(voiceChannelProvider
                .select((v) => v.currentChannelId != null));
    final stats = _live ? _stats : null;

    final live = _liveSection(stats, inCall);
    return SettingsPage(children: [
      _presetSection(s),
      // Status by exception: no section at all while nothing is live.
      ?live,
      _nsSection(s, stats),
      _hpfSection(s),
      _eqSection(s),
      _deessSection(s, stats),
      _levelerSection(s, stats),
      _upwardSection(s, stats),
      _compSection(s, stats),
      _limiterSection(s, stats),
    ]);
  }

  Widget _presetSection(VoiceChainSettings s) {
    return SettingsSection(children: [
      _Choice<VoicePreset>(
        title: 'Preset',
        subtitle: _presetMeaning(s.preset),
        value: s.preset,
        options: [
          for (final p in VoicePreset.values)
            if (p != VoicePreset.custom || s.preset == VoicePreset.custom)
              (p, p.label),
        ],
        onChanged: (p) {
          if (p == VoicePreset.custom) return;
          unawaited(_guard(context, () => _n.applyPreset(p)));
        },
      ),
    ]);
  }

  Widget? _liveSection(VoiceLiveStats? stats, bool inCall) {
    final mic = widget.micTest;
    final children = <Widget>[];
    if (stats != null) {
      if (stats.inputDb != null) {
        children.add(_MeterRow(title: 'Input', db: stats.inputDb!));
      }
      if (stats.outputDb != null) {
        children.add(_MeterRow(title: 'Output', db: stats.outputDb!));
      }
    } else if (mic != null && !inCall) {
      children
        ..add(MicTestRow(controller: mic))
        ..add(ListenableBuilder(
          listenable: mic,
          builder: (context, _) => mic.recording
              ? ValueListenableBuilder<double>(
                  valueListenable: mic.levelDb,
                  builder: (context, db, _) =>
                      _MeterRow(title: 'Input', db: db),
                )
              : const SizedBox.shrink(),
        ))
        ..add(MicTestPanel(controller: mic))
        ..add(const SettingsNote("Stage readouts show while you're in a call."));
    }
    if (children.isEmpty) return null;
    return SettingsSection(title: 'Live', children: children);
  }

  /// A stage's live readout beside its name, while the chain runs and the
  /// stage is on.
  Widget? _readout(bool on, double? db, {bool boost = false}) {
    if (!on || db == null) return null;
    final shown = boost ? db : -db.abs();
    return HollowBadge(_dbLabel(shown, decimals: 1),
        kind: HollowBadgeKind.mono);
  }

  Widget _nsSection(VoiceChainSettings s, VoiceLiveStats? stats) {
    final ns = s.ns;
    final running =
        stats == null ? null : _engineLine(ns.on, stats, chosen: ns.engine);
    return SettingsSection(children: [
      _StageSwitch(
        title: 'Noise suppression',
        subtitle: 'Removes keyboard, fan and room noise.',
        value: ns.on,
        onChanged: (v) => _edit((x) => x.copyWith(ns: x.ns.copyWith(on: v))),
      ),
      if (ns.on) ...[
        _Choice<NsEngine>(
          title: 'Engine',
          // While the chain runs, what it runs says more than what each
          // choice means.
          subtitle: running ?? switch (ns.engine) {
            NsEngine.auto =>
              'DPDFNet, or RNNoise when your mic or device needs the lighter one.',
            NsEngine.dpdfnet => 'The clearest. Adds about 50 ms of delay.',
            NsEngine.rnnoise => 'The lightest. Adds about 10 ms of delay.',
          },
          value: ns.engine,
          options: [for (final e in NsEngine.values) (e, e.label)],
          onChanged: (e) =>
              _edit((x) => x.copyWith(ns: x.ns.copyWith(engine: e))),
        ),
        _Param(
          title: 'Strength',
          help: 'Lower keeps a little of the room, which helps whispers and '
              'laughter.',
          value: ns.strength,
          min: 0,
          max: 1,
          divisions: 20,
          label: _pct,
          onChanged: (v, persist) => _edit(
              (x) => x.copyWith(ns: x.ns.copyWith(strength: v)),
              persist: persist),
        ),
        SettingsSwitchRow(
          title: 'Keep laughter',
          subtitle: 'Lets a laugh or a shout through right after you speak. '
              'A loud noise next to your voice can get through too.',
          value: ns.keepsLaughter,
          onChanged: (v) => _edit((x) => x.copyWith(
              ns: x.ns.copyWith(keepLoud: v ? kKeepLaughterAmount : 0))),
        ),
      ],
    ]);
  }

  Widget _hpfSection(VoiceChainSettings s) {
    return SettingsSection(children: [
      _StageSwitch(
        title: 'High-pass filter',
        subtitle: 'Cuts rumble and hum below the frequency you pick.',
        value: s.hpf.on,
        onChanged: (v) => _edit((x) => x.copyWith(hpf: x.hpf.copyWith(on: v))),
      ),
      if (s.hpf.on)
        _Choice<int>(
          title: 'Cutoff',
          value: s.hpf.hz,
          options: [for (final hz in VoiceRanges.hpfHz) (hz, '$hz Hz')],
          onChanged: (hz) =>
              _edit((x) => x.copyWith(hpf: x.hpf.copyWith(hz: hz))),
        ),
    ]);
  }

  Widget _eqSection(VoiceChainSettings s) {
    final eq = s.eq;
    final curve = eq.curve;
    return SettingsSection(children: [
      _StageSwitch(
        title: 'EQ',
        subtitle: 'Shapes the tone of your voice.',
        value: eq.on,
        onChanged: (v) => _edit((x) => x.copyWith(eq: x.eq.copyWith(on: v))),
      ),
      if (eq.on) ...[
        _Choice<EqCurve>(
          title: 'Curve',
          value: curve,
          options: [
            for (final c in EqCurve.values)
              if (c != EqCurve.custom || curve == EqCurve.custom) (c, c.label),
          ],
          onChanged: (c) {
            if (c == EqCurve.custom) return;
            _edit((x) => x.copyWith(eq: x.eq.copyWith(bands: c.bands)));
          },
        ),
        Padding(
          padding: const EdgeInsets.symmetric(vertical: HollowSpacing.sm),
          child: EqCurvePreview(bands: eq.bands),
        ),
        SettingsExpandRow(
          title: 'Bands',
          subtitle: eq.bands.isEmpty
              ? 'No bands'
              : '${eq.bands.length} of ${VoiceRanges.eqMaxBands}',
          children: [
            if (eq.bands.isEmpty)
              const HollowEmptyState(
                dense: true,
                title: 'No bands. Add one, or pick a curve.',
              ),
            for (var i = 0; i < eq.bands.length; i++) ..._bandRows(eq, i),
            if (eq.bands.length < VoiceRanges.eqMaxBands)
              Padding(
                padding: const EdgeInsets.only(top: HollowSpacing.sm),
                child: Align(
                  alignment: AlignmentDirectional.centerStart,
                  child: HollowButton.ghost(
                    compact: !SettingsDensity.touchOf(context),
                    touch: SettingsDensity.touchOf(context),
                    onPressed: () => _edit((x) => x.copyWith(
                        eq: x.eq.copyWith(bands: [
                          ...x.eq.bands,
                          const EqBand(
                              kind: EqKind.peak, hz: 1000, gainDb: 0, q: 1),
                        ]))),
                    child: const Text('Add band'),
                  ),
                ),
              ),
          ],
        ),
      ],
    ]);
  }

  List<Widget> _bandRows(EqSettings eq, int i) {
    final b = eq.bands[i];
    final touch = SettingsDensity.touchOf(context);
    void setBand(EqBand next, {bool persist = true}) => _edit((x) {
          final bands = x.eq.bands.toList();
          if (i >= bands.length) return x;
          bands[i] = next;
          return x.copyWith(eq: x.eq.copyWith(bands: bands));
        }, persist: persist);
    return [
      const SizedBox(height: HollowSpacing.md),
      HollowSectionHeader(
        'Band ${i + 1}',
        dense: true,
        action: HollowIconButton(
          icon: LucideIcons.trash2,
          label: 'Remove band ${i + 1}',
          size: touch ? 44 : 32,
          onPressed: () => _edit((x) {
            final bands = x.eq.bands.toList();
            if (i < bands.length) bands.removeAt(i);
            return x.copyWith(eq: x.eq.copyWith(bands: bands));
          }),
        ),
      ),
      _Choice<EqKind>(
        title: 'Shape',
        value: b.kind,
        options: [for (final k in EqKind.values) (k, k.label)],
        onChanged: (k) => setBand(b.copyWith(kind: k)),
      ),
      _Param(
        title: 'Frequency',
        value: _hzToT(b.hz),
        min: 0,
        max: 1,
        divisions: 100,
        label: (t) => _hzLabel(_tToHz(t)),
        onChanged: (t, persist) =>
            setBand(b.copyWith(hz: _tToHz(t)), persist: persist),
      ),
      _Param(
        title: 'Gain',
        value: b.gainDb,
        min: VoiceRanges.eqGainDb.min,
        max: VoiceRanges.eqGainDb.max,
        divisions: 48,
        label: (v) => _dbLabel(v, decimals: 1),
        onChanged: (v, persist) =>
            setBand(b.copyWith(gainDb: v), persist: persist),
      ),
      _Param(
        title: 'Q',
        help: 'How wide the band is. Lower is wider.',
        value: b.q,
        min: VoiceRanges.eqQ.min,
        max: VoiceRanges.eqQ.max,
        divisions: 99,
        label: (v) => v.toStringAsFixed(1),
        onChanged: (v, persist) => setBand(b.copyWith(q: v), persist: persist),
      ),
    ];
  }

  Widget _deessSection(VoiceChainSettings s, VoiceLiveStats? stats) {
    return SettingsSection(children: [
      _StageSwitch(
        title: 'De-esser',
        subtitle: 'Softens sharp s and sh sounds.',
        value: s.deess.on,
        readout: _readout(s.deess.on, stats?.deessGrDb),
        onChanged: (v) =>
            _edit((x) => x.copyWith(deess: x.deess.copyWith(on: v))),
      ),
      if (s.deess.on)
        _Param(
          title: 'Amount',
          value: s.deess.amount,
          min: 0,
          max: 1,
          divisions: 20,
          label: _pct,
          onChanged: (v, persist) => _edit(
              (x) => x.copyWith(deess: x.deess.copyWith(amount: v)),
              persist: persist),
        ),
    ]);
  }

  Widget _levelerSection(VoiceChainSettings s, VoiceLiveStats? stats) {
    final l = s.leveler;
    return SettingsSection(children: [
      _StageSwitch(
        title: 'Automatic level',
        subtitle:
            'Brings your voice to a steady level, and only moves while you speak.',
        value: l.on,
        readout: _readout(l.on, stats?.levelerDb, boost: true),
        onChanged: (v) =>
            _edit((x) => x.copyWith(leveler: x.leveler.copyWith(on: v))),
      ),
      if (l.on) ...[
        _Param(
          title: 'Target',
          help: 'The speech level it aims for.',
          value: l.targetDb,
          min: VoiceRanges.levelerTargetDb.min,
          max: VoiceRanges.levelerTargetDb.max,
          divisions: 24,
          label: (v) => _dbLabel(v),
          onChanged: (v, persist) => _edit(
              (x) => x.copyWith(leveler: x.leveler.copyWith(targetDb: v)),
              persist: persist),
        ),
        _Param(
          title: 'Max boost',
          help: 'The most it raises a quiet mic.',
          value: l.maxBoostDb,
          min: VoiceRanges.levelerMaxBoostDb.min,
          max: VoiceRanges.levelerMaxBoostDb.max,
          divisions: 24,
          label: (v) => _dbLabel(v),
          onChanged: (v, persist) => _edit(
              (x) => x.copyWith(leveler: x.leveler.copyWith(maxBoostDb: v)),
              persist: persist),
        ),
      ],
    ]);
  }

  Widget _upwardSection(VoiceChainSettings s, VoiceLiveStats? stats) {
    final u = s.upward;
    void set(UpwardSettings Function(UpwardSettings) f, {bool persist = true}) =>
        _edit((x) => x.copyWith(upward: f(x.upward)), persist: persist);
    return SettingsSection(children: [
      _StageSwitch(
        title: 'Upward compressor',
        subtitle: 'Lifts quiet words without lifting the room.',
        value: u.on,
        readout: _readout(u.on, stats?.upwardDb, boost: true),
        onChanged: (v) => set((x) => x.copyWith(on: v)),
      ),
      if (u.on) ...[
        _Param(
          title: 'Threshold',
          help: 'Words quieter than this get lifted.',
          value: u.thresholdDb,
          min: VoiceRanges.upwardThresholdDb.min,
          max: VoiceRanges.upwardThresholdDb.max,
          divisions: 50,
          label: (v) => _dbLabel(v),
          onChanged: (v, p) => set((x) => x.copyWith(thresholdDb: v), persist: p),
        ),
        _Param(
          title: 'Ratio',
          help: 'Lower lifts quiet words more. 1:1 lifts nothing.',
          value: u.ratio,
          min: VoiceRanges.upwardRatio.min,
          max: VoiceRanges.upwardRatio.max,
          divisions: 14,
          label: (v) => '${v.toStringAsFixed(2)}:1',
          onChanged: (v, p) => set((x) => x.copyWith(ratio: v), persist: p),
        ),
        SettingsSwitchRow(
          title: 'Automatic floor',
          subtitle: 'Sounds below the floor are left alone, so the room stays '
              'quiet.',
          value: u.floorDb == null,
          onChanged: (auto) => set((x) => auto
              ? x.copyWith(autoFloor: true)
              : x.copyWith(floorDb: x.effectiveFloorDb)),
        ),
        if (u.floorDb != null)
          _Param(
            title: 'Floor',
            value: u.floorDb!,
            min: VoiceRanges.upwardFloorDb.min,
            max: VoiceRanges.upwardFloorDb.max,
            divisions: 70,
            label: (v) => _dbLabel(v),
            onChanged: (v, p) => set((x) => x.copyWith(floorDb: v), persist: p),
          ),
        _Param(
          title: 'Knee',
          help: 'How gently it starts working around the threshold.',
          value: u.kneeDb,
          min: VoiceRanges.upwardKneeDb.min,
          max: VoiceRanges.upwardKneeDb.max,
          divisions: 20,
          label: (v) => '${v.round()} dB',
          onChanged: (v, p) => set((x) => x.copyWith(kneeDb: v), persist: p),
        ),
        _attack(u.attackMs, VoiceRanges.upwardAttackMs, 99,
            (v, p) => set((x) => x.copyWith(attackMs: v), persist: p)),
        _release(u.releaseMs, VoiceRanges.upwardReleaseMs, 99,
            (v, p) => set((x) => x.copyWith(releaseMs: v), persist: p)),
      ],
    ]);
  }

  Widget _compSection(VoiceChainSettings s, VoiceLiveStats? stats) {
    final c = s.comp;
    void set(CompSettings Function(CompSettings) f, {bool persist = true}) =>
        _edit((x) => x.copyWith(comp: f(x.comp)), persist: persist);
    return SettingsSection(children: [
      _StageSwitch(
        title: 'Compressor',
        subtitle: 'Tames loud peaks.',
        value: c.on,
        readout: _readout(c.on, stats?.compGrDb),
        onChanged: (v) => set((x) => x.copyWith(on: v)),
      ),
      if (c.on) ...[
        _Param(
          title: 'Threshold',
          help: 'Sound louder than this gets turned down.',
          value: c.thresholdDb,
          min: VoiceRanges.compThresholdDb.min,
          max: VoiceRanges.compThresholdDb.max,
          divisions: 40,
          label: (v) => _dbLabel(v),
          onChanged: (v, p) => set((x) => x.copyWith(thresholdDb: v), persist: p),
        ),
        _Param(
          title: 'Ratio',
          help: 'How hard it turns loud sound down. At 3:1, 3 dB over the '
              'threshold comes out 1 dB over.',
          value: c.ratio,
          min: VoiceRanges.compRatio.min,
          max: VoiceRanges.compRatio.max,
          divisions: 18,
          label: (v) => '${v.toStringAsFixed(1)}:1',
          onChanged: (v, p) => set((x) => x.copyWith(ratio: v), persist: p),
        ),
        _attack(c.attackMs, VoiceRanges.compAttackMs, 199,
            (v, p) => set((x) => x.copyWith(attackMs: v), persist: p)),
        _release(c.releaseMs, VoiceRanges.compReleaseMs, 99,
            (v, p) => set((x) => x.copyWith(releaseMs: v), persist: p)),
        SettingsSwitchRow(
          title: 'Automatic makeup',
          subtitle: 'Raises your voice back up after compression.',
          value: c.makeupDb == null,
          onChanged: (auto) => set((x) =>
              auto ? x.copyWith(autoMakeup: true) : x.copyWith(makeupDb: 0)),
        ),
        if (c.makeupDb != null)
          _Param(
            title: 'Makeup',
            value: c.makeupDb!,
            min: VoiceRanges.compMakeupDb.min,
            max: VoiceRanges.compMakeupDb.max,
            divisions: 48,
            label: (v) => _dbLabel(v, decimals: 1),
            onChanged: (v, p) => set((x) => x.copyWith(makeupDb: v), persist: p),
          ),
      ],
    ]);
  }

  Widget _limiterSection(VoiceChainSettings s, VoiceLiveStats? stats) {
    final l = s.limiter;
    void set(LimiterSettings Function(LimiterSettings) f, {bool persist = true}) =>
        _edit((x) => x.copyWith(limiter: f(x.limiter)), persist: persist);
    return SettingsSection(children: [
      _StageSwitch(
        title: 'Limiter',
        subtitle: 'Keeps your voice from ever clipping.',
        value: l.on,
        readout: _readout(l.on, stats?.limiterGrDb),
        onChanged: (v) => set((x) => x.copyWith(on: v)),
      ),
      if (l.on) ...[
        _Param(
          title: 'Ceiling',
          help: 'Nothing goes louder than this.',
          value: l.ceilingDb,
          min: VoiceRanges.limiterCeilingDb.min,
          max: VoiceRanges.limiterCeilingDb.max,
          divisions: 12,
          label: (v) => _dbLabel(v, decimals: 1),
          onChanged: (v, p) => set((x) => x.copyWith(ceilingDb: v), persist: p),
        ),
        _release(l.releaseMs, VoiceRanges.limiterReleaseMs, 49,
            (v, p) => set((x) => x.copyWith(releaseMs: v), persist: p)),
      ],
    ]);
  }

  Widget _attack(double v, VoiceRange r, int divisions,
          void Function(double, bool) onChanged) =>
      _Param(
        title: 'Attack',
        help: 'How fast it reacts when a sound starts.',
        value: v,
        min: r.min,
        max: r.max,
        divisions: divisions,
        label: _msLabel,
        onChanged: onChanged,
      );

  Widget _release(double v, VoiceRange r, int divisions,
          void Function(double, bool) onChanged) =>
      _Param(
        title: 'Release',
        help: 'How fast it lets go when a sound stops.',
        value: v,
        min: r.min,
        max: r.max,
        divisions: divisions,
        label: _msLabel,
        onChanged: onChanged,
      );
}

/// What noise suppression is running, in plain words, or why it fell back.
/// Null when the readout says nothing worth a line. An engine [chosen] by name
/// only ever falls back on an error, so a timing, mic or core-count reason is
/// never shown against it (a readout from before the choice reached the chain
/// says only what runs); DPDFNet chosen by name on a device too slow for it
/// says so.
@visibleForTesting
String? engineStatusLine(bool nsOn, VoiceLiveStats stats,
        {NsEngine chosen = NsEngine.auto}) =>
    _engineLine(nsOn, stats, chosen: chosen);

String? _engineLine(bool nsOn, VoiceLiveStats stats,
    {required NsEngine chosen}) {
  if (!nsOn) return null;
  final engine = stats.engine;
  if (engine == null) return null;
  if (engine == 'off') {
    return "Noise suppression couldn't start, so the call uses its basic "
        'noise filter.';
  }
  final name = switch (engine) {
    'dpdfnet' => 'DPDFNet',
    'rnnoise' => 'RNNoise',
    _ => null,
  };
  if (name == null) return null;
  final auto = chosen == NsEngine.auto;
  final why = switch (stats.fallback) {
    'narrowband' when auto => 'this mic sends narrowband audio, like a '
        'Bluetooth headset in call mode',
    'slow' when auto => "this device can't keep up with DPDFNet",
    'few_cores' when auto => 'this device has few processor cores',
    'error' when chosen != NsEngine.rnnoise => 'DPDFNet stopped with an error',
    _ => null,
  };
  if (why != null && engine == 'rnnoise') return 'Using RNNoise because $why.';
  // DPDFNet chosen by name keeps running on a device that falls behind.
  if (engine == 'dpdfnet' &&
      chosen == NsEngine.dpdfnet &&
      stats.fallback == 'slow') {
    return "This device can't keep up with DPDFNet, so others may hear your "
        'voice break up. Automatic would switch to RNNoise.';
  }
  final ms = stats.nsMs;
  return ms == null
      ? 'Running $name'
      : 'Running $name (${ms.toStringAsFixed(1)} ms per frame)';
}

/// A slider or meter beside its row's name on desktop, as SettingsSliderRow.
const double _kControlWidth = 200;

/// Room for the widest readout ("-12.0 dB", "1000 ms").
const double _kReadoutWidth = 72;

String _pct(double v) => '${(v * 100).round()}%';

String _dbLabel(double v, {int decimals = 0}) {
  final r = double.parse(v.toStringAsFixed(decimals));
  final sign = r > 0 ? '+' : '';
  return '$sign${r == 0 ? (0.0).toStringAsFixed(decimals) : r.toStringAsFixed(decimals)} dB';
}

String _msLabel(double v) =>
    v < 10 ? '${v.toStringAsFixed(1)} ms' : '${v.round()} ms';

double _tToHz(double t) {
  final hz = VoiceRanges.eqHz.min * math.pow(1000, t.clamp(0.0, 1.0));
  return hz < 1000 ? hz.roundToDouble() : (hz / 10).roundToDouble() * 10;
}

double _hzToT(double hz) =>
    (math.log(hz / VoiceRanges.eqHz.min) / math.log(1000)).clamp(0.0, 1.0);

String _hzLabel(double hz) => hz >= 1000
    ? '${(hz / 1000).toStringAsFixed(hz >= 10000 ? 0 : 1)} kHz'
    : '${hz.round()} Hz';

/// A choice among a few chips that goes under its name whenever the chips do
/// not fit beside it (narrow dialogs, large text).
class _Choice<T> extends StatelessWidget {
  final String title;
  final String? subtitle;
  final T value;
  final List<(T, String)> options;
  final ValueChanged<T> onChanged;

  const _Choice({
    super.key,
    required this.title,
    this.subtitle,
    required this.value,
    required this.options,
    required this.onChanged,
  });

  @override
  Widget build(BuildContext context) => SettingsRow(
        title: title,
        subtitle: subtitle,
        wideTrailing: true,
        stackWhenNarrow: true,
        trailing: Wrap(
          spacing: HollowSpacing.sm,
          runSpacing: HollowSpacing.sm,
          children: [
            for (final (opt, label) in options)
              HollowChip(
                label: label,
                selected: opt == value,
                onTap: () => onChanged(opt),
              ),
          ],
        ),
      );
}

/// A stage's on switch, with its live readout beside the name.
class _StageSwitch extends StatelessWidget {
  final String title;
  final String subtitle;
  final bool value;
  final Widget? readout;
  final ValueChanged<bool> onChanged;

  const _StageSwitch({
    required this.title,
    required this.subtitle,
    required this.value,
    required this.onChanged,
    this.readout,
  });

  @override
  Widget build(BuildContext context) => SettingsSwitchRow(
        title: title,
        subtitle: subtitle,
        value: value,
        titleTrailing: readout,
        trailingTop: true,
        onChanged: onChanged,
      );
}

/// One setting's slider. Applies while it moves and saves on release; [help]
/// shows on hover on desktop, never on touch.
class _Param extends StatelessWidget {
  final String title;
  final String? help;
  final double value;
  final double min;
  final double max;
  final int divisions;
  final String Function(double) label;
  final void Function(double value, bool persist) onChanged;

  const _Param({
    required this.title,
    this.help,
    required this.value,
    required this.min,
    required this.max,
    required this.divisions,
    required this.label,
    required this.onChanged,
  });

  /// Snaps to the slider's steps, without float noise.
  double _snap(double v) {
    final step = (max - min) / divisions;
    final k = ((v - min) / step).round();
    return double.parse((min + k * step).toStringAsFixed(4));
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final touch = SettingsDensity.touchOf(context);
    final text = label(value);
    final slider = Semantics(
      label: title,
      child: HollowSlider(
        value: value.clamp(min, max).toDouble(),
        min: min,
        max: max,
        divisions: divisions,
        label: text,
        onChanged: (v) => onChanged(_snap(v), false),
        onChangeEnd: (v) => onChanged(_snap(v), true),
      ),
    );
    final readout = SizedBox(
      width: _kReadoutWidth,
      child: Text(
        text,
        textAlign: TextAlign.right,
        style: HollowTypography.monoSmall.copyWith(
          color: hollow.textSecondary,
          fontFeatures: const [FontFeature.tabularFigures()],
        ),
      ),
    );
    return SettingsRow(
      title: title,
      titleWidget: help == null || touch
          ? null
          : HollowTooltip(message: help!, child: Text(title)),
      subtitle: touch ? help : null,
      wideTrailing: true,
      trailing: touch
          ? Row(children: [Expanded(child: slider), readout])
          : Row(
              mainAxisSize: MainAxisSize.min,
              children: [SizedBox(width: _kControlWidth, child: slider), readout],
            ),
    );
  }
}

/// A live level: a bar over -60..0 dBFS and the number.
class _MeterRow extends StatelessWidget {
  final String title;
  final double db;
  const _MeterRow({required this.title, required this.db});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final touch = SettingsDensity.touchOf(context);
    final floor = MicLevelCapture.meterFloorDb;
    final level = ((db - floor) / -floor).clamp(0.0, 1.0);
    final bar = HollowProgressBar(value: level, semanticLabel: '$title level');
    final readout = SizedBox(
      width: _kReadoutWidth,
      child: Text(
        db <= floor ? 'Silent' : _dbLabel(db),
        textAlign: TextAlign.right,
        style: HollowTypography.monoSmall.copyWith(
          color: hollow.textSecondary,
          fontFeatures: const [FontFeature.tabularFigures()],
        ),
      ),
    );
    return SettingsRow(
      title: title,
      wideTrailing: true,
      trailing: touch
          ? Row(children: [Expanded(child: bar), readout])
          : Row(
              mainAxisSize: MainAxisSize.min,
              children: [SizedBox(width: _kControlWidth, child: bar), readout],
            ),
    );
  }
}

/// The EQ's summed response over 20 Hz to 20 kHz, ±12 dB.
class EqCurvePreview extends StatelessWidget {
  final List<EqBand> bands;
  const EqCurvePreview({super.key, required this.bands});

  static const double height = 88;

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Semantics(
      label: 'EQ curve',
      child: SizedBox(
        height: height,
        width: double.infinity,
        child: CustomPaint(
          painter: _EqCurvePainter(
            bands: bands,
            line: hollow.textSecondary,
            grid: hollow.border,
            fill: hollow.elevated,
            radius: hollow.radiusMd,
          ),
        ),
      ),
    );
  }
}

/// The magnitude in dB of [bands] at [hz], as the chain's biquads (RBJ
/// cookbook at 48 kHz) shape it.
@visibleForTesting
double eqResponseDb(List<EqBand> bands, double hz) {
  const fs = 48000.0;
  var db = 0.0;
  for (final b in bands) {
    final a = math.pow(10, b.gainDb / 40).toDouble();
    final w0 = 2 * math.pi * b.hz / fs;
    final cw = math.cos(w0);
    final alpha = math.sin(w0) / (2 * b.q);
    late double b0, b1, b2, a0, a1, a2;
    switch (b.kind) {
      case EqKind.peak:
        b0 = 1 + alpha * a;
        b1 = -2 * cw;
        b2 = 1 - alpha * a;
        a0 = 1 + alpha / a;
        a1 = -2 * cw;
        a2 = 1 - alpha / a;
      case EqKind.lowShelf:
        final s = 2 * math.sqrt(a) * alpha;
        b0 = a * ((a + 1) - (a - 1) * cw + s);
        b1 = 2 * a * ((a - 1) - (a + 1) * cw);
        b2 = a * ((a + 1) - (a - 1) * cw - s);
        a0 = (a + 1) + (a - 1) * cw + s;
        a1 = -2 * ((a - 1) + (a + 1) * cw);
        a2 = (a + 1) + (a - 1) * cw - s;
      case EqKind.highShelf:
        final s = 2 * math.sqrt(a) * alpha;
        b0 = a * ((a + 1) + (a - 1) * cw + s);
        b1 = -2 * a * ((a - 1) + (a + 1) * cw);
        b2 = a * ((a + 1) + (a - 1) * cw - s);
        a0 = (a + 1) - (a - 1) * cw + s;
        a1 = 2 * ((a - 1) - (a + 1) * cw);
        a2 = (a + 1) - (a - 1) * cw - s;
    }
    final w = 2 * math.pi * hz / fs;
    // |B(e^jw)| / |A(e^jw)|
    double mag(double c0, double c1, double c2) {
      final re = c0 + c1 * math.cos(w) + c2 * math.cos(2 * w);
      final im = -c1 * math.sin(w) - c2 * math.sin(2 * w);
      return math.sqrt(re * re + im * im);
    }

    final h = mag(b0, b1, b2) / mag(a0, a1, a2);
    if (h > 0) db += 20 * math.log(h) / math.ln10;
  }
  return db;
}

class _EqCurvePainter extends CustomPainter {
  final List<EqBand> bands;
  final Color line;
  final Color grid;
  final Color fill;
  final double radius;

  _EqCurvePainter({
    required this.bands,
    required this.line,
    required this.grid,
    required this.fill,
    required this.radius,
  });

  static const double _rangeDb = 12;

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    canvas.drawRRect(RRect.fromRectAndRadius(rect, Radius.circular(radius)),
        Paint()..color = fill);
    final gridPaint = Paint()
      ..color = grid
      ..strokeWidth = 1;
    final mid = size.height / 2;
    canvas.drawLine(Offset(0, mid), Offset(size.width, mid), gridPaint);
    for (final hz in const [100.0, 1000.0, 10000.0]) {
      final x = _hzToT(hz) * size.width;
      canvas.drawLine(Offset(x, 0), Offset(x, size.height), gridPaint);
    }
    final path = Path();
    const steps = 160;
    for (var i = 0; i <= steps; i++) {
      final t = i / steps;
      final hz = VoiceRanges.eqHz.min * math.pow(1000, t).toDouble();
      final db = eqResponseDb(bands, hz).clamp(-_rangeDb, _rangeDb);
      final y = mid - db / _rangeDb * (size.height / 2 - 4);
      final x = t * size.width;
      if (i == 0) {
        path.moveTo(x, y);
      } else {
        path.lineTo(x, y);
      }
    }
    canvas.drawPath(
        path,
        Paint()
          ..color = line
          ..style = PaintingStyle.stroke
          ..strokeWidth = 2);
  }

  @override
  bool shouldRepaint(_EqCurvePainter old) =>
      !EqSettings(bands: old.bands).sameAs(EqSettings(bands: bands)) ||
      old.line != line ||
      old.grid != grid ||
      old.fill != fill;
}
