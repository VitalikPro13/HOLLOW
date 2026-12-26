import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/camera_blur_provider.dart';
import 'package:hollow/src/core/providers/camera_preview_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/core/services/camera_preview.dart';
import 'package:hollow/src/theme/hollow_colors.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/ui/call/camera_blur_control.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

/// "Blur background" (#31), hidden where this app cannot do it.
class CameraBlurRow extends ConsumerStatefulWidget {
  const CameraBlurRow({super.key});

  @override
  ConsumerState<CameraBlurRow> createState() => _CameraBlurRowState();
}

class _CameraBlurRowState extends ConsumerState<CameraBlurRow> {
  @override
  void initState() {
    super.initState();
    // A read made before the message store opened would stick.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && ref.read(cameraBlurProvider).hasError) {
        ref.invalidate(cameraBlurProvider);
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final blur = ref.watch(cameraBlurViewProvider);
    if (!blur.offered) return const SizedBox.shrink();
    ref.watch(cameraBlurRowShownProvider);
    return SettingsSwitchRow(
      title: 'Blur background',
      stackWhenNarrow: true,
      titleTrailing: blur.working ? const HollowSpinner() : null,
      subtitle: switch (blur.trouble) {
        CameraBlurTrouble.none => 'Blurs the room, but bits can show when you '
            'move. People near the camera stay sharp.',
        CameraBlurTrouble.tooSlow =>
          cameraBlurProblemText(CameraBlurProblem.tooSlow),
        CameraBlurTrouble.noPerson =>
          cameraBlurProblemText(CameraBlurProblem.noPerson),
      },
      info: 'Runs on this device. A slow device may send a smaller picture or '
          'blur everything.',
      value: blur.on && !blur.working,
      onChanged: (_) => chooseCameraBlur(context, !blur.chosen),
    );
  }
}

/// "Check your camera": the picture others would get, blur and all, though
/// mirrored.
class CameraCheckRow extends ConsumerWidget {
  const CameraCheckRow({super.key});

  Future<void> _open(BuildContext context, CameraPreview preview,
      CameraBlurNewsNotifier news) async {
    var opened = true;
    final refused = await news
        .refusedDuring(() async => opened = await preview.open())
        .catchError((_) => false);
    if (!context.mounted || opened) return;
    HollowToast.show(
        context,
        refused
            ? cameraBlurProblemText(CameraBlurProblem.notStarted)
            : 'No camera found, or another app is using it',
        type: HollowToastType.error);
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final touch = SettingsDensity.touchOf(context);
    final preview = ref.watch(cameraPreviewProvider);
    final inCall =
        ref.watch(callProvider.select((c) => c.status != CallStatus.idle)) ||
            ref.watch(voiceChannelProvider.select((v) => v.isInVoiceChannel));
    final cameraOn =
        ref.watch(callProvider.select((c) => c.isVideoEnabled)) ||
            ref.watch(voiceChannelProvider.select((v) => v.isCameraOn));
    final closed = preview.state == CameraPreviewState.closed;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        SettingsRow(
          title: 'Check your camera',
          enabled: !inCall,
          stackWhenNarrow: true,
          stackLeadShare: 0.6,
          subtitle: !inCall
              ? 'See yourself before a call.'
              : cameraOn
                  ? 'Your own picture in the call already shows this.'
                  : 'Not during a call. Turn your camera on there to see '
                      'yourself.',
          trailing: HollowButton.outline(
            compact: !touch,
            touch: touch,
            onPressed: inCall
                ? null
                : closed
                    ? () => unawaited(_open(context, preview,
                        ref.read(cameraBlurNewsProvider.notifier)))
                    : () => unawaited(preview.close()),
            child: Text(closed ? 'Turn on' : 'Turn off'),
          ),
        ),
        if (!closed)
          Padding(
            padding: const EdgeInsets.only(bottom: HollowSpacing.md),
            child: _Picture(renderer: preview.renderer),
          ),
      ],
    );
  }
}

class _Picture extends StatelessWidget {
  const _Picture({required this.renderer});

  final RTCVideoRenderer? renderer;

  static const double _mostHeight = 405;
  static const double _mostHeightTouch = 320;

  /// The room is taken before the camera says its shape, so nothing below moves
  /// when the picture comes or the camera is opened again.
  @override
  Widget build(BuildContext context) {
    final touch = SettingsDensity.touchOf(context);
    // A phone is held upright.
    final shape = touch &&
            MediaQuery.orientationOf(context) == Orientation.portrait
        ? 9 / 16
        : 16 / 9;
    return LayoutBuilder(
      builder: (context, column) => SizedBox(
        width: column.maxWidth,
        height: math.min(
            touch ? _mostHeightTouch : _mostHeight, column.maxWidth / shape),
        child: Align(
          alignment: AlignmentDirectional.topStart,
          child: _picture(context, shape),
        ),
      ),
    );
  }

  Widget _picture(BuildContext context, double shape) {
    final renderer = this.renderer;
    if (renderer == null) return _box(context, shape, const _Wait());
    return ValueListenableBuilder(
      valueListenable: renderer,
      builder: (context, frame, _) => _box(
        context,
        frame.width > 0 ? frame.aspectRatio : shape,
        frame.width > 0
            // Mirrored, as your own picture in a call.
            ? RTCVideoView(renderer, mirror: true)
            : const _Wait(),
      ),
    );
  }

  Widget _box(BuildContext context, double shape, Widget child) => AspectRatio(
        aspectRatio: shape,
        child: ClipRRect(
          borderRadius: BorderRadius.circular(HollowTheme.of(context).radiusLg),
          child: Semantics(
            label: 'Your camera',
            child: ColoredBox(color: HollowColors.mediaBlack, child: child),
          ),
        ),
      );
}

class _Wait extends StatelessWidget {
  const _Wait();

  @override
  Widget build(BuildContext context) => const Center(
      child: HollowSpinner.medium(color: HollowColors.onMedia));
}
