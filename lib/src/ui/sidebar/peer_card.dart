import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/core/message_preview.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/name_text.dart';
import 'package:hollow/src/ui/components/status_dot.dart';
import 'package:hollow/src/ui/components/support_glyph.dart';
import 'package:hollow/src/ui/shell/user_context_menu.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

class PeerCard extends ConsumerWidget {
  final String peerId;
  final bool isSelected;
  final bool isEncrypted;
  final bool isOnline;
  final ChatMessage? lastMessage;
  final String Function(DateTime) formatTime;
  final VoidCallback onTap;

  const PeerCard({
    super.key,
    required this.peerId,
    required this.isSelected,
    required this.isEncrypted,
    this.isOnline = true,
    required this.lastMessage,
    required this.formatTime,
    required this.onTap,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final peerProfile = ref.watch(profileProvider.select((p) => p[peerId]));
    final peerName = displayNameForPeer(peerProfile, peerId);
    final radius = BorderRadius.circular(hollow.radiusMd);
    final isDmMuted = !ref.watch(notificationSettingsProvider
        .select((s) => s.isDmEnabled(peerId)));
    final hasUnread = !isSelected &&
        !isDmMuted &&
        ref.watch(unreadProvider.select((s) => s.isDmUnread(peerId)));

    final card = HollowPressable(
      onTap: onTap,
      subtle: true,
      borderRadius: radius,
      backgroundColor: isSelected ? hollow.accentMuted : null,
      hoverColor: hollow.elevated,
        padding: const EdgeInsets.symmetric(
          horizontal: HollowSpacing.md,
          vertical: HollowSpacing.sm + 2,
        ),
        child: Row(
            children: [
              Stack(
                clipBehavior: Clip.none,
                children: [
                  HollowAvatar(peerId: peerId, size: 36),
                  Positioned(
                    right: hollow.avatarDotInset(36),
                    bottom: hollow.avatarDotInset(36),
                    child: Container(
                      decoration: BoxDecoration(
                        color: hollow.surface,
                        shape: BoxShape.circle,
                      ),
                      padding: const EdgeInsets.all(HollowSpacing.xxs),
                      child: StatusDot(
                        color: isOnline ? hollow.success : hollow.textSecondary,
                        size: 8,
                        filled: isOnline,
                        semanticLabel: isOnline ? 'Online' : 'Offline',
                      ),
                    ),
                  ),
                ],
              ),
              if (isEncrypted) ...[
                const SizedBox(width: HollowSpacing.xs),
                Icon(
                  LucideIcons.lock,
                  size: 12,
                  color: hollow.success,
                ),
              ],
              const SizedBox(width: HollowSpacing.sm + 2),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Row(
                      children: [
                        Flexible(
                          child: NameText(
                            peerName,
                            paint: switch (
                                ref.chosenNamePaintOf(peerId, hollow)) {
                              final p? when isSelected =>
                                namePaintOnSelected(p, hollow),
                              final p? => p,
                              null => NamePaint([hollow.textPrimary]),
                            },
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: HollowTypography.label.copyWith(
                              fontWeight: isSelected || hasUnread
                                  ? FontWeight.w600
                                  : FontWeight.w400,
                            ),
                          ),
                        ),
                        SupportNameGlyph(peerId: peerId),
                      ],
                    ),
                    if (lastMessage != null) ...[
                      const SizedBox(height: HollowSpacing.xxs),
                      Text(
                        lastMessage!.isMe
                            ? 'You: ${lastMessage!.previewText}'
                            : lastMessage!.previewText,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: HollowTypography.bodySmall.copyWith(
                          color: hollow.textSecondary,
                        ),
                      ),
                    ],
                  ],
                ),
              ),
              if (lastMessage != null || hasUnread)
                Padding(
                  padding:
                      const EdgeInsets.only(left: HollowSpacing.sm),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      if (lastMessage != null)
                        Text(
                          formatTime(lastMessage!.timestamp),
                          style: HollowTypography.caption.copyWith(
                            color: hollow.textSecondary,
                          ),
                        ),
                      if (hasUnread) ...[
                        const SizedBox(width: HollowSpacing.xs),
                        Container(
                          width: 8,
                          height: 8,
                          decoration: BoxDecoration(
                            color: hollow.accent,
                            shape: BoxShape.circle,
                          ),
                        ),
                      ],
                    ],
                  ),
                ),
            ],
          ),
      );

    return Padding(
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.sm,
        vertical: HollowSpacing.xxs,
      ),
      // Right click opens the conversation menu (issue #61): the full user
      // menu plus the rows that only make sense on a DM row.
      child: ContextMenuTarget(
        semanticLabel: 'Conversation actions',
        onOpen: (anchor) => showUserContextMenu(
          context: context,
          ref: ref,
          peerId: peerId,
          surface: UserMenuSurface.dmTile,
          anchor: anchor,
        ),
        child: card,
      ),
    );
  }
}
