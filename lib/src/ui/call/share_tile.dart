import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/media_route_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/theme/hollow_colors.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/call/call_person_tile.dart';
import 'package:hollow/src/ui/call/call_route.dart';
import 'package:hollow/src/ui/call/call_stage_data.dart';
import 'package:hollow/src/ui/call/call_theme.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/components/name_text.dart';
import 'package:hollow/src/ui/components/share_quality_chip.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// A screen share on the stage, in its three states (issue #38): an OFFER
/// nothing streams from until Watch, someone else's LIVE share with Stop
/// watching on it, and your own share saying who is watching.
class ShareTile extends ConsumerWidget {
  final CallShare share;

  /// [CallTileSize.large] or [CallTileSize.strip].
  final CallTileSize size;
  final VoidCallback? onTap;

  /// What [onTap] does, for a screen reader, when it is not the usual focus.
  final String? tapHint;
  final VoidCallback? onWatch;
  final VoidCallback? onStopWatching;

  /// Asks again for a watched share that never connected.
  final Future<void> Function()? onRetryWatch;
  final VoidCallback? onStopSharing;

  /// The labels and controls on a live share; the fullscreen stage fades them
  /// with the rest of its chrome.
  final bool chromeVisible;

  /// How far a large tile's top row (title, Stop watching) sits in from its
  /// edges; the fullscreen stage's strip toggle lines up on it.
  static const double chromeInset = HollowSpacing.md;

  const ShareTile({
    super.key,
    required this.share,
    required this.size,
    this.onTap,
    this.tapHint,
    this.onWatch,
    this.onStopWatching,
    this.onRetryWatch,
    this.onStopSharing,
    this.chromeVisible = true,
  });

  bool get _large => size == CallTileSize.large;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final body = share.isOffer
        ? _offer(hollow, ref.watch(shownNameColorProvider(share.master)))
        : _live(context, ref, hollow);
    Widget tile = ClipRRect(
      borderRadius: BorderRadius.circular(hollow.radiusLg),
      child: body,
    );
    if (!share.isOffer && onTap != null) {
      tile = MouseRegion(
        cursor: SystemMouseCursors.click,
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: onTap,
          child: tile,
        ),
      );
    }
    return Semantics(
      label: share.isMine
          ? 'Your screen'
          : share.isOffer
              ? '${share.name} is sharing their screen'
              : "${share.name}'s screen",
      button: !share.isOffer && onTap != null,
      hint: onTap == null ? null : tapHint,
      child: tile,
    );
  }

  Widget _offer(HollowTheme hollow, String field) {
    final who = NameLine(
      name: share.name,
      paint: callNamePaint(hollow,
          isSelf: false,
          master: share.master,
          field: field),
      rest: ' is sharing',
      style: (_large
              ? HollowTypography.label
              : HollowTypography.caption.copyWith(fontWeight: FontWeight.w500))
          .copyWith(color: hollow.textSecondary),
    );
    final watch = HollowButton.outline(
      compact: true,
      icon: _large ? const Icon(LucideIcons.eye, size: 14) : null,
      semanticLabel: 'Watch ${share.name}\'s screen',
      onPressed: onWatch,
      child: const Text('Watch'),
    );
    return ColoredBox(
      color: hollow.elevated,
      child: Padding(
        padding: const EdgeInsets.all(HollowSpacing.sm),
        // A crowded grid makes tiles short: the offer shrinks, never clips.
        child: Center(
          child: FittedBox(
          fit: BoxFit.scaleDown,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: _large
                ? [
                    Icon(LucideIcons.monitor,
                        size: 24, color: hollow.textTertiary),
                    const SizedBox(height: HollowSpacing.sm),
                    who,
                    if (share.quality != null) ...[
                      const SizedBox(height: HollowSpacing.xxs),
                      Text(
                        callQualityText(share.quality!),
                        style: HollowTypography.monoSmall
                            .copyWith(color: hollow.textTertiary),
                      ),
                    ],
                    const SizedBox(height: HollowSpacing.md),
                    watch,
                  ]
                : [
                    Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Icon(LucideIcons.monitor,
                            size: 14, color: hollow.textTertiary),
                        const SizedBox(width: HollowSpacing.xs),
                        Flexible(child: who),
                      ],
                    ),
                    const SizedBox(height: HollowSpacing.xs),
                    watch,
                  ],
          ),
          ),
        ),
      ),
    );
  }

  Widget _live(BuildContext context, WidgetRef ref, HollowTheme hollow) {
    final media = callMediaTheme(hollow);
    final renderer = share.renderer;
    final title = share.isMine ? 'Your screen' : "${share.name}'s screen";
    final titlePaint =
        callNamePaint(media,
            isSelf: share.isMine,
            master: share.master,
            field: ref.watch(shownNameColorProvider(share.master)));
    final titleColor = titlePaint.color;
    final children = <Widget>[
      if (renderer != null)
        RepaintBoundary(
          child: RTCVideoView(
            renderer,
            objectFit: RTCVideoViewObjectFit.RTCVideoViewObjectFitContain,
          ),
        )
      else if (share.isMine)
        Center(
          child: Icon(LucideIcons.monitorUp,
              size: 24, color: media.textSecondary),
        )
      else
        _ShareConnecting(
          large: _large,
          color: media.textSecondary,
          onRetry: onRetryWatch,
        ),
    ];

    if (!_large) {
      children.add(Positioned(
        left: HollowSpacing.xs,
        right: HollowSpacing.xs,
        bottom: HollowSpacing.xs,
        child: Align(
          alignment: Alignment.bottomLeft,
          child: CallMediaLabel(
            padding: const EdgeInsets.symmetric(
              horizontal: HollowSpacing.xs,
              vertical: HollowSpacing.xxs,
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(LucideIcons.monitor, size: 14, color: titleColor),
                const SizedBox(width: HollowSpacing.xs),
                Flexible(
                  child: NameText(
                    share.isMine ? 'Your screen' : share.name,
                    paint: titlePaint,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: HollowTypography.caption
                        .copyWith(fontWeight: FontWeight.w500),
                  ),
                ),
              ],
            ),
          ),
        ),
      ));
    } else {
      Widget chrome(Widget child) => AnimatedOpacity(
            opacity: chromeVisible ? 1 : 0,
            duration: HollowDurations.fast,
            child: IgnorePointer(ignoring: !chromeVisible, child: child),
          );
      // One row across the top. The control always stays; the watcher line
      // and then the title drop out as the tile narrows.
      final control = share.isMine
          ? CallScrimButton(
              icon: LucideIcons.monitorOff,
              label: 'Stop sharing',
              onTap: onStopSharing,
            )
          : CallScrimButton(
              icon: LucideIcons.eyeOff,
              label: 'Stop watching',
              onTap: onStopWatching,
            );
      children.add(Positioned(
        left: chromeInset,
        right: chromeInset,
        top: chromeInset,
        child: chrome(LayoutBuilder(builder: (context, box) {
          final showTitle = box.maxWidth >= _kTitleWidth;
          final showWatchers = share.isMine &&
              share.watchers.isNotEmpty &&
              box.maxWidth >= _kWatchersWidth;
          return Row(
            children: [
              if (showTitle)
                Expanded(
                  child: Align(
                    alignment: Alignment.centerLeft,
                    child: CallMediaLabel(
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Flexible(
                            child: NameText(title,
                                paint: titlePaint,
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: HollowTypography.label),
                          ),
                          if (share.quality != null || renderer != null) ...[
                            const SizedBox(width: HollowSpacing.sm),
                            _QualityText(
                              renderer: share.isMine ? null : renderer,
                              sourceLabel: share.quality,
                              color: media.textSecondary,
                            ),
                          ],
                          if (share.route != null)
                            _ShareRouteText(
                              route: share.route!,
                              sharerName: share.name,
                              color: media.textSecondary,
                            ),
                        ],
                      ),
                    ),
                  ),
                )
              else
                const Spacer(),
              if (showWatchers) ...[
                const SizedBox(width: HollowSpacing.sm),
                _WatcherLine(
                    masters: share.watchers, firstName: share.firstWatcherName),
              ],
              const SizedBox(width: HollowSpacing.sm),
              control,
            ],
          );
        })),
      ));
    }

    return ColoredBox(
      color: HollowColors.mediaBlack,
      child: Stack(fit: StackFit.expand, children: children),
    );
  }
}

/// A watched share with no picture yet. Past [_giveUpAfter] it says so and
/// offers the watch again; Stop watching stays in the tile's top row.
class _ShareConnecting extends StatefulWidget {
  final bool large;
  final Color color;
  final Future<void> Function()? onRetry;

  const _ShareConnecting({
    required this.large,
    required this.color,
    required this.onRetry,
  });

  @override
  State<_ShareConnecting> createState() => _ShareConnectingState();
}

const Duration _giveUpAfter = Duration(seconds: 10);

class _ShareConnectingState extends State<_ShareConnecting> {
  Timer? _timer;
  bool _stuck = false;

  @override
  void initState() {
    super.initState();
    _timer = Timer(_giveUpAfter, () {
      if (mounted) setState(() => _stuck = true);
    });
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final retry = widget.onRetry;
    final text = HollowTypography.caption.copyWith(color: widget.color);
    if (!_stuck) {
      return Center(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            HollowSpinner(color: widget.color),
            if (widget.large) ...[
              const SizedBox(height: HollowSpacing.sm),
              Text('Connecting', style: text),
            ],
          ],
        ),
      );
    }
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(HollowSpacing.sm),
        child: FittedBox(
          fit: BoxFit.scaleDown,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(
                widget.large
                    ? "Couldn't connect to this share"
                    : "Couldn't connect",
                textAlign: TextAlign.center,
                style: widget.large
                    ? HollowTypography.label.copyWith(color: widget.color)
                    : text,
              ),
              if (widget.large && retry != null) ...[
                const SizedBox(height: HollowSpacing.md),
                CallScrimButton(
                  icon: LucideIcons.refreshCw,
                  label: 'Try again',
                  onTap: () => retry().catchError((Object _) {}),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

/// Narrower than these, the live share's top row sheds its title, then its
/// watcher line.
const double _kTitleWidth = 260;
const double _kWatchersWidth = 440;

/// The received resolution once frames arrive, the sharer's label until then.
class _QualityText extends StatelessWidget {
  final RTCVideoRenderer? renderer;
  final String? sourceLabel;
  final Color color;

  const _QualityText({
    required this.renderer,
    required this.sourceLabel,
    required this.color,
  });

  @override
  Widget build(BuildContext context) {
    Widget text(String label) => Text(
          label.isEmpty ? '' : callQualityText(label),
          style: HollowTypography.monoSmall.copyWith(
            color: color,
            fontFeatures: const [FontFeature.tabularFigures()],
          ),
        );
    final r = renderer;
    if (r == null) return text(sourceLabel ?? '');
    return ValueListenableBuilder<RTCVideoValue>(
      valueListenable: r,
      builder: (_, v, _) => text(ShareQualityChip.receivedLabel(
          v.width.toInt(), v.height.toInt(), sourceLabel)),
    );
  }
}

/// How a watched share reaches us, in the title row's quiet voice. Over video
/// it is a word in the label, never a second scrim.
class _ShareRouteText extends ConsumerWidget {
  final ProviderListenable<MediaRoute?> route;
  final String sharerName;
  final Color color;

  const _ShareRouteText({
    required this.route,
    required this.sharerName,
    required this.color,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final current = ref.watch(route);
    if (current == null) return const SizedBox.shrink();
    final words = shareRouteWords(current, sharerName);
    return Padding(
      padding: const EdgeInsets.only(left: HollowSpacing.sm),
      child: HollowTooltip(
        message: words.tip,
        child: Semantics(
          container: true,
          label: '${words.label}. ${words.tip}',
          excludeSemantics: true,
          child: Text(
            words.label,
            maxLines: 1,
            style: HollowTypography.caption.copyWith(color: color),
          ),
        ),
      ),
    );
  }
}

/// "Mira is watching" or "2 watching", with up to three faces.
class _WatcherLine extends ConsumerWidget {
  final List<String> masters;
  final String? firstName;
  const _WatcherLine({required this.masters, this.firstName});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final profiles = ref.watch(profileProvider);
    final text = masters.length == 1
        ? '${firstName ?? displayNameFor(profiles, masters.first)} is watching'
        : '${masters.length} watching';
    return CallMediaLabel(
      padding: const EdgeInsets.fromLTRB(
        HollowSpacing.xs,
        HollowSpacing.xs,
        HollowSpacing.sm,
        HollowSpacing.xs,
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          for (final m in masters.take(3)) ...[
            HollowAvatar(peerId: m, size: 18, frameId: ''),
            const SizedBox(width: HollowSpacing.xs),
          ],
          Flexible(
            child: Text(text, maxLines: 1, overflow: TextOverflow.ellipsis),
          ),
        ],
      ),
    );
  }
}

/// A text control laid over video: Stop watching, Stop sharing.
class CallScrimButton extends StatelessWidget {
  final IconData icon;
  final String label;
  final VoidCallback? onTap;

  const CallScrimButton({
    super.key,
    required this.icon,
    required this.label,
    required this.onTap,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return HollowPressable(
      onTap: onTap,
      borderRadius: BorderRadius.circular(hollow.radiusMd),
      backgroundColor: HollowColors.mediaScrim,
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.sm,
        vertical: HollowSpacing.xs,
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(icon, size: 14, color: HollowColors.onMedia),
          const SizedBox(width: HollowSpacing.xs),
          Text(label,
              style:
                  HollowTypography.label.copyWith(color: HollowColors.onMedia)),
        ],
      ),
    );
  }
}
