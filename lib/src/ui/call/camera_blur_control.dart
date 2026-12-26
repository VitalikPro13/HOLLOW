import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/camera_blur_provider.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/ui/call/call_person_tile.dart';
import 'package:hollow/src/ui/call/call_stage_data.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/mobile/mobile_call_chrome.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

const IconData kCameraBlurIcon = LucideIcons.squareUserRound;

/// What the person reads when blur changes what their camera does.
String cameraBlurProblemText(CameraBlurProblem problem) => switch (problem) {
      CameraBlurProblem.notStarted =>
        "Blur isn't working. Your camera stayed off.",
      CameraBlurProblem.kept =>
        "Blur isn't working on that camera, so the old one stays on.",
      CameraBlurProblem.stopped => 'Blur stopped working, so your camera is off.',
      CameraBlurProblem.quiet =>
        'Your camera stopped sending a picture, so it was turned off.',
      CameraBlurProblem.tooSlow =>
        'This device is too slow to keep you sharp, so your whole picture is '
            'blurred.',
      CameraBlurProblem.noPerson =>
        "Blur can't find you, so your whole picture is blurred.",
    };

/// Shows [news] wherever the person is in the app, unless the setting already
/// says the same in front of them.
void showCameraBlurNews(BuildContext context, CameraBlurNews news) {
  final allBlurred = news.problem == CameraBlurProblem.tooSlow ||
      news.problem == CameraBlurProblem.noPerson;
  if (allBlurred &&
      ProviderScope.containerOf(context, listen: false)
          .exists(cameraBlurRowShownProvider)) {
    return;
  }
  HollowToast.show(context, cameraBlurProblemText(news.problem),
      type: allBlurred ? HollowToastType.info : HollowToastType.error,
      duration: const Duration(seconds: 5));
}

/// Switches blur to [on], at once on a running camera.
void chooseCameraBlur(BuildContext context, bool on) {
  final container = ProviderScope.containerOf(context, listen: false);
  final overlay = Overlay.maybeOf(context, rootOverlay: true);
  unawaited(container
      .read(cameraBlurProvider.notifier)
      .choose(on)
      .catchError((Object e) {
    // The menu this came from is gone by now.
    if (overlay == null || !overlay.mounted) return;
    HollowToast.show(overlay.context,
        friendlyError(e, fallback: "Couldn't save that setting. Try again."),
        type: HollowToastType.error, overlayState: overlay);
  }));
}

/// "Blur background" for a call's More menu, null where no camera can blur.
HollowMenuItem? cameraBlurMenuItem(BuildContext context, CameraBlurView blur) =>
    !blur.offered
        ? null
        : HollowMenuItem(
            icon: kCameraBlurIcon,
            label: 'Blur background',
            isChecked: blur.on && !blur.working,
            trailing: blur.working
                ? (blur.chosen ? 'Turning on' : 'Turning off')
                : null,
            onTap: () => chooseCameraBlur(context, !blur.chosen),
          );

/// A person on a phone's call screen. Your own picture carries the blur
/// switch: the row of controls has no room for an eighth. Its icon is the same
/// on and off, so after a press the picture says in words what came of it.
class MobileOwnPicture extends ConsumerStatefulWidget {
  const MobileOwnPicture({
    super.key,
    required this.person,
    required this.size,
    this.avatarSize,
  });

  final CallPerson person;
  final CallTileSize size;
  final double? avatarSize;

  static const Duration wordTime = Duration(seconds: 2);

  @override
  ConsumerState<MobileOwnPicture> createState() => _MobileOwnPictureState();
}

class _MobileOwnPictureState extends ConsumerState<MobileOwnPicture> {
  bool _pressed = false;
  String? _word;
  Timer? _wordTimer;

  @override
  void dispose() {
    _wordTimer?.cancel();
    super.dispose();
  }

  /// Only once native answered, never on the press itself.
  void _answered(CameraBlurView blur) {
    if (!_pressed || blur.working) return;
    _pressed = false;
    if (ref.read(cameraBlurLiveProvider) == null) return;
    setState(() => _word = blur.on ? 'Blur on' : 'Blur off');
    _wordTimer?.cancel();
    _wordTimer = Timer(MobileOwnPicture.wordTime, () {
      if (mounted) setState(() => _word = null);
    });
  }

  @override
  Widget build(BuildContext context) {
    final person = widget.person;
    final own = person.isSelf && person.cameraOn;
    final tile = CallPersonTile(
        person: person,
        size: widget.size,
        avatarSize: widget.avatarSize,
        note: own ? _word : null);
    if (!own) return tile;
    ref.listen(cameraBlurViewProvider, (_, next) => _answered(next));
    final blur = ref.watch(cameraBlurViewProvider);
    if (!blur.offered) return tile;
    return Stack(
      fit: StackFit.expand,
      children: [
        tile,
        Positioned(
          top: 0,
          right: 0,
          child: MobileScrimIconButton(
            small: true,
            icon: kCameraBlurIcon,
            selected: blur.on && !blur.working,
            busy: blur.working,
            label: switch (blur) {
              CameraBlurView(working: true, chosen: true) =>
                'Turning on background blur',
              CameraBlurView(working: true) => 'Turning off background blur',
              CameraBlurView(on: true) => 'Turn off background blur',
              _ => 'Turn on background blur',
            },
            onTap: () {
              _pressed = true;
              chooseCameraBlur(context, !blur.chosen);
            },
          ),
        ),
      ],
    );
  }
}
