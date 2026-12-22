import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/hollow_text_link.dart';
import 'package:hollow/src/ui/settings/channel_override_dropdown.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// What one server may notify you about, and per channel where a channel
/// should differ. Everything applies at once.
class ServerNotificationsPage extends ConsumerWidget {
  final String serverId;
  const ServerNotificationsPage({super.key, required this.serverId});

  static String _describe(NotificationLevel level) => switch (level) {
        NotificationLevel.all => 'Every message in the channels you can see',
        NotificationLevel.mentions =>
          'Only when someone mentions you, or @everyone',
        NotificationLevel.nothing => 'Nothing, not even a mention',
      };

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final touch = SettingsDensity.touchOf(context);
    final state = ref.watch(notificationSettingsProvider);
    final notifier = ref.read(notificationSettingsProvider.notifier);
    final level = state.serverLevelOf(serverId);
    final serverName = ref.watch(serverListProvider)[serverId]?.name ?? 'This server';
    // Only channels this device lists: naming a restricted or hidden one would
    // leak it.
    final allAsync = ref.watch(serverChannelsProvider(serverId));
    final channels = [
      ...?ref.watch(shownServerChannelsProvider(serverId))?.values,
    ]..sort((a, b) => a.name.toLowerCase().compareTo(b.name.toLowerCase()));

    return SettingsPage(
      title: 'Notifications',
      children: [
        SettingsChoiceRow<NotificationLevel>(
          title: serverName,
          subtitle: _describe(level),
          value: level,
          options: const [
            (NotificationLevel.all, 'All messages'),
            (NotificationLevel.mentions, 'Mentions only'),
            (NotificationLevel.nothing, 'Nothing'),
          ],
          onChanged: (l) => notifier.setServerLevel(serverId, l),
        ),
        SettingsSection(
          title: 'Channels',
          subtitle: "A channel set here ignores the server's choice",
          children: [
            if (!allAsync.hasValue && allAsync.hasError)
              SettingsLoadFailed(
                title: "The channels didn't load",
                onRetry: () =>
                    ref.invalidate(serverChannelsProvider(serverId)),
              )
            else if (!allAsync.hasValue)
              const SizedBox.shrink()
            else if (channels.isEmpty)
              HollowEmptyState(
                  dense: true,
                  title: allAsync.requireValue.isEmpty
                      ? 'No channels yet'
                      : 'No channels you can see')
            else
              for (final c in channels)
                SettingsRow(
                  key: ValueKey(c.channelId),
                  title: c.name,
                  leading: Icon(
                    c.channelType == ChannelType.voice
                        ? LucideIcons.volume2
                        : LucideIcons.hash,
                    size: 16,
                    color: hollow.textSecondary,
                  ),
                  trailing: ChannelOverrideDropdown(
                    value: notifier.channelOverride(serverId, c.channelId),
                    onChanged: (l) =>
                        notifier.setChannelOverride(serverId, c.channelId, l),
                  ),
                ),
            if (!touch) ...[
              const SizedBox(height: HollowSpacing.md),
              Text.rich(
                TextSpan(
                  style: HollowTypography.bodySmall
                      .copyWith(color: hollow.textSecondary),
                  children: [
                    const TextSpan(text: 'Every server at once lives in '),
                    WidgetSpan(
                      alignment: PlaceholderAlignment.baseline,
                      baseline: TextBaseline.alphabetic,
                      child: HollowTextLink(
                        'Settings, Notifications',
                        onTap: () => openSettings(ref.read,
                            category: SettingsCategory.notifications),
                      ),
                    ),
                  ],
                ),
              ),
            ],
          ],
        ),
      ],
    );
  }
}
