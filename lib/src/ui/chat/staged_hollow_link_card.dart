import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/hollow_link_utils.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';

class StagedHollowLinkCard extends ConsumerWidget {
  final HollowLink link;
  final VoidCallback onDismiss;

  const StagedHollowLinkCard({
    super.key,
    required this.link,
    required this.onDismiss,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    // With no shop surface a pasted redeem link stays plain text: the composer
    // must not name a shop it is not showing.
    if (link.type == HollowLinkType.redeem &&
        !ref.watch(shopAvailableProvider)) {
      return const SizedBox.shrink();
    }

    final hollow = Theme.of(context).extension<HollowTheme>()!;

    final String title;
    final String subtitle;
    final Color subtitleColor;
    final IconData icon;

    switch (link.type) {
      case HollowLinkType.serverInvite:
        icon = LucideIcons.server;
        final servers = ref.watch(serverListProvider);
        final serverInfo = servers[link.id];
        if (serverInfo != null) {
          title = serverInfo.name;
          subtitle =
              '${serverInfo.memberCount} ${serverInfo.memberCount == 1 ? 'member' : 'members'}  ·  Already joined';
          subtitleColor = hollow.success;
        } else {
          title = 'Server invite';
          subtitle = 'You haven\'t joined this server';
          subtitleColor = hollow.textSecondary;
        }
      case HollowLinkType.roomInvite:
        icon = LucideIcons.messageCircle;
        title = 'Room invite';
        subtitle = 'Room: ${link.id}';
        subtitleColor = hollow.textSecondary;
      case HollowLinkType.recovery:
        icon = LucideIcons.lifeBuoy;
        title = 'Recovery pool invite';
        subtitle = 'Server: ${link.id}';
        subtitleColor = hollow.textSecondary;
      case HollowLinkType.conference:
        icon = LucideIcons.video;
        title = 'Conference invite';
        subtitle = 'Meeting: ${link.id}';
        subtitleColor = hollow.textSecondary;
      case HollowLinkType.redeem:
        icon = LucideIcons.gift;
        title = 'Support code';
        subtitle = 'A Hollow Shop code';
        subtitleColor = hollow.textSecondary;
    }

    return Container(
      padding: const EdgeInsets.fromLTRB(
          HollowSpacing.md, HollowSpacing.sm, HollowSpacing.md, 0),
      decoration: BoxDecoration(
        color: hollow.surface,
        border: Border(top: BorderSide(color: hollow.border)),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: [
          Icon(icon, color: hollow.textSecondary, size: 20),
          const SizedBox(width: HollowSpacing.md),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Text(
                  title,
                  style: HollowTypography.label.copyWith(
                    color: hollow.textPrimary,
                  ),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
                const SizedBox(height: HollowSpacing.xxs),
                Text(
                  subtitle,
                  style: HollowTypography.caption
                      .copyWith(color: subtitleColor),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ],
            ),
          ),
          HollowPressable(
            onTap: onDismiss,
            semanticLabel: 'Remove link preview',
            padding: const EdgeInsets.all(HollowSpacing.xs),
            child:
                Icon(LucideIcons.x, size: 16, color: hollow.textSecondary),
          ),
        ],
      ),
    );
  }
}
