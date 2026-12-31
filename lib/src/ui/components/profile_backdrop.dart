import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/profile_background_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/reduce_motion.dart';
import 'package:hollow/src/rust/api/network.dart' show BackgroundArt;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/components/animated_gif_image.dart';

/// Whether the profile surfaces below stand on a person's background picture (#187).
///
/// The picture belongs to its owner, so it may be anything: text and controls sit on
/// opaque [ProfilePanel]s with a hairline, and only solid or scrim buttons touch the
/// picture. Absent, every surface draws exactly as it does without the feature.
class ProfileBackdrop extends InheritedWidget {
  /// Null when the surface has no background.
  final ProfileBackground? _background;

  const ProfileBackdrop._(this._background, {required super.child});

  static ProfileBackdrop? _of(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<ProfileBackdrop>();

  static bool on(BuildContext context) => _of(context)?._background != null;

  @override
  bool updateShouldNotify(ProfileBackdrop old) =>
      !identical(_background, old._background);
}

/// Puts [peerId]'s background picture behind the [child] surface when they have one.
///
/// None for a blocked person or under reduce transparency. The frame stands from the
/// profile alone, so nothing moves when the picture lands. Building this ASKS other
/// people for a picture not held here, so only a surface that draws it may.
class ProfileBackdropScope extends ConsumerWidget {
  final String peerId;

  /// The server the surface was opened in, whose members may hold the picture.
  final String? serverId;

  /// The value to show instead of the saved one, for the settings preview.
  final String? value;
  final Widget child;

  const ProfileBackdropScope({
    super.key,
    required this.peerId,
    this.serverId,
    this.value,
    required this.child,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final String value =
        this.value ?? ref.watch(savedBackgroundProvider(peerId));
    final me = ref.watch(identityProvider.select((i) => i.peerId));
    final opaque = ref.watch(reduceTransparencyProvider);
    final hidden =
        value.isEmpty ||
        (peerId != me && ref.watch(peerBlockedProvider(peerId))) ||
        // Not read yet counts as on: what follows asks other people.
        (opaque.valueOrNull ?? opaque.isLoading);
    final key = (peerId: peerId, value: value, serverId: serverId);
    // ONE shape whatever the answer, so [child] keeps its state.
    return ProfileBackdrop._(
      hidden ? null : ref.watch(profileBackgroundProvider(key)),
      child: child,
    );
  }
}

/// The picture filling a profile surface behind [child]; [child] alone without one.
class ProfileBackdropFill extends StatelessWidget {
  final Widget child;

  const ProfileBackdropFill({super.key, required this.child});

  @override
  Widget build(BuildContext context) {
    final background = ProfileBackdrop._of(context)?._background;
    return Stack(
      fit: StackFit.passthrough,
      children: [
        if (background != null)
          Positioned.fill(
            child: ColoredBox(
              // What the banner's place shows without a banner.
              color: HollowTheme.of(context).elevated,
              child: ProfileBackgroundPicture(background),
            ),
          ),
        KeyedSubtree(key: const ValueKey('content'), child: child),
      ],
    );
  }
}

/// A background picture: the still, then its animation in the same place once that can
/// play. Nothing is drawn until the still is here, and from then on a picture leaves
/// only when the next one can take its place, also when [background] changes.
class ProfileBackgroundPicture extends StatefulWidget {
  final ProfileBackground background;
  final double width;
  final double height;

  const ProfileBackgroundPicture(
    this.background, {
    super.key,
    this.width = double.infinity,
    this.height = double.infinity,
  });

  @override
  State<ProfileBackgroundPicture> createState() =>
      _ProfileBackgroundPictureState();
}

class _ProfileBackgroundPictureState extends State<ProfileBackgroundPicture>
    with SingleTickerProviderStateMixin {
  /// While this runs, a picture that is ready is simply there: it came with the
  /// surface. After it, one fades in.
  late final Timer _prompt;
  late final AnimationController _opacity;

  /// The last art there was: a changed background starts without any.
  BackgroundArt? _art;

  /// The bytes on screen, null until the first can paint.
  Uint8List? _drawn;

  bool get _reduced => ReduceMotionController.instance.effective.value;

  Uint8List? get _wanted => _reduced ? _art?.still : _art?.animation ?? _art?.still;

  @override
  void initState() {
    super.initState();
    _prompt = Timer(const Duration(milliseconds: 100), () {});
    _opacity = AnimationController(vsync: this);
    _art = widget.background.art;
  }

  @override
  void didUpdateWidget(ProfileBackgroundPicture old) {
    super.didUpdateWidget(old);
    _art = widget.background.art ?? _art;
  }

  @override
  void dispose() {
    _prompt.cancel();
    _opacity.dispose();
    super.dispose();
  }

  void _ready(Uint8List bytes) {
    // A still may finish after its animation.
    if (identical(_drawn, _wanted)) return;
    final first = _drawn == null;
    setState(() => _drawn = bytes);
    if (!first) return;
    if (_prompt.isActive || _reduced) {
      _opacity.value = 1;
    } else {
      _opacity.animateTo(
        1,
        duration: HollowDurations.normal,
        curve: HollowCurves.enter,
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    // A boundary, so a moving picture repaints nothing in front of it.
    return RepaintBoundary(
      child: ExcludeSemantics(
        child: ValueListenableBuilder(
          valueListenable: ReduceMotionController.instance.effective,
          builder: (context, _, _) {
            final art = _art;
            if (art == null) return const SizedBox.shrink();
            final wanted = _wanted!;
            // Once the wanted one is drawn the others go: a see-through picture
            // would show them.
            final pictures = identical(_drawn, wanted)
                ? [wanted]
                : (Set<Uint8List>.identity()
                    ..addAll([?_drawn, art.still, wanted]));
            return FadeTransition(
              opacity: _opacity,
              child: Stack(
                fit: StackFit.passthrough,
                children: [
                  for (final bytes in pictures)
                    AnimatedGifImage(
                      key: ObjectKey(bytes),
                      bytes: bytes,
                      width: widget.width,
                      height: widget.height,
                      errorWidget: const SizedBox.shrink(),
                      onReady: () => _ready(bytes),
                    ),
                ],
              ),
            );
          },
        ),
      ),
    );
  }
}

/// An opaque panel holding text over the picture. The hairline keeps its edge on a
/// picture of its own colour.
class ProfilePanel extends StatelessWidget {
  final Widget child;
  final EdgeInsets padding;

  const ProfilePanel({
    super.key,
    required this.child,
    this.padding = const EdgeInsets.all(HollowSpacing.md),
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final radius = BorderRadius.circular(hollow.radiusMd);
    return Container(
      decoration: BoxDecoration(color: hollow.overlay, borderRadius: radius),
      foregroundDecoration: BoxDecoration(
        border: Border.all(color: hollow.border),
        borderRadius: radius,
      ),
      padding: padding,
      child: child,
    );
  }
}
