import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/seat_notice_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

const kAfkRoomLine = 'This is the AFK room. Every microphone here is off and '
    'nobody hears anything.';
const kAfkRoomOpenedLine =
    "This isn't the AFK room any more. You're muted until you unmute yourself.";
const kAfkFirstLine = 'Hollow does this when your computer had no input for '
    'that long. You can turn it off in Audio and video settings.';

/// What the banner says about how we came to sit in [room].
String seatNoticeText(SeatNotice notice, {required String room, String by = ''}) =>
    switch (notice.kind) {
      SeatNoticeKind.moved => '$by moved you to $room',
      SeatNoticeKind.away =>
        'You were moved to $room after ${notice.minutes} minutes away',
      SeatNoticeKind.opened => kAfkRoomOpenedLine,
    };

/// The lasting notice of a voice room (#109): who moved us here and the way back, or that
/// the room is, or is about to be, the silent AFK room. Nothing otherwise.
class SeatBanner extends ConsumerWidget {
  const SeatBanner({
    super.key,
    required this.serverId,
    required this.channelId,
    this.padding = EdgeInsets.zero,
    this.touch = false,
  });

  final String serverId;
  final String channelId;

  /// Around the banner when it shows.
  final EdgeInsets padding;

  /// On a phone: its buttons take a finger.
  final bool touch;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final (here, room, silent, falls) = ref.watch(voiceChannelProvider.select(
        (v) => (
              v.currentServerId == serverId && v.currentChannelId == channelId,
              v.currentChannelName,
              v.isSilent,
              v.fallsSilent,
            )));
    if (!here) return const SizedBox.shrink();
    final own = ref.watch(seatNoticeProvider);
    final notice = own != null &&
            own.serverId == serverId &&
            own.channelId == channelId
        ? own
        : null;
    if (notice == null && !silent && !falls) return const SizedBox.shrink();

    final by = notice?.by;
    final lines = [
      if (notice != null)
        seatNoticeText(notice,
            room: room ?? 'this room',
            by: by == null ? '' : ref.serverName(serverId, by)),
      if (notice?.first ?? false) kAfkFirstLine,
      if (falls) kFallsSilentLine,
      if (silent) kAfkRoomLine,
    ];
    final hollow = HollowTheme.of(context);
    final back = notice?.from == null
        ? null
        : HollowButton.outline(
            compact: true,
            onPressed: () => _goBack(context, ref),
            child: const Text('Go back'),
          );
    return Padding(
      padding: padding,
      child: Semantics(
        container: true,
        liveRegion: true,
        child: Container(
          padding: const EdgeInsets.symmetric(
              horizontal: HollowSpacing.md, vertical: HollowSpacing.sm),
          decoration: BoxDecoration(
            color: hollow.elevated,
            borderRadius: BorderRadius.circular(hollow.radiusLg),
          ),
          child: Row(
            children: [
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    for (final (i, line) in lines.indexed)
                      Padding(
                        padding: EdgeInsets.only(
                            top: i == 0 ? 0 : HollowSpacing.xxs),
                        child: Text(
                          line,
                          style: i == 0
                              ? HollowTypography.label
                                  .copyWith(color: hollow.textPrimary)
                              : HollowTypography.bodySmall
                                  .copyWith(color: hollow.textSecondary),
                        ),
                      ),
                  ],
                ),
              ),
              if (back != null) ...[
                const SizedBox(width: HollowSpacing.sm),
                HollowButtonTouchScope(touch: touch, child: back),
              ],
              if (notice != null) ...[
                SizedBox(width: touch ? HollowSpacing.xs : HollowSpacing.sm),
                HollowIconButton(
                  icon: LucideIcons.x,
                  label: 'Close',
                  size: touch ? 44 : 32,
                  onPressed: () => ref.read(seatNoticeProvider.notifier).close(),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }

  Future<void> _goBack(BuildContext context, WidgetRef ref) async {
    try {
      await ref.read(seatNoticeProvider.notifier).goBack();
    } catch (e) {
      if (!context.mounted) return;
      HollowToast.show(
          context, friendlyError(e, fallback: "Couldn't go back"),
          type: HollowToastType.error);
    }
  }
}
