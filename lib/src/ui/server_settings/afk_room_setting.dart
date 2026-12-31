import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/afk_room_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/overlay_anchor.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The minutes the node takes (`AFK_MINUTES`).
const kAfkMinutes = [5, 15, 30, 60];

/// What a room starts with once it is named.
const kAfkMinutesDefault = 15;

/// The server's AFK voice room and how long someone is away before their own app takes
/// them there (#109).
class AfkRoomRows extends ConsumerStatefulWidget {
  final String serverId;
  const AfkRoomRows({super.key, required this.serverId});

  @override
  ConsumerState<AfkRoomRows> createState() => _AfkRoomRowsState();
}

class _AfkRoomRowsState extends ConsumerState<AfkRoomRows> {
  /// What the rows show after a change, until the saved value says the same: a read right
  /// after the write still sees the old one.
  ({String? room, int minutes})? _shown;

  Future<void> _set(String? room, int minutes) async {
    final before = _shown;
    setState(() => _shown = (room: room, minutes: minutes));
    try {
      await crdt_api.setServerAfkVoice(
          serverId: widget.serverId,
          channelId: room ?? '',
          minutes: room == null ? 0 : minutes);
    } catch (e) {
      if (!mounted) return;
      setState(() => _shown = before);
      HollowToast.show(
          context, friendlyError(e, fallback: "Couldn't save that. Try again."),
          type: HollowToastType.error);
    }
  }

  @override
  Widget build(BuildContext context) {
    // Someone else's change shows over ours: the read that follows it is the newer word.
    ref.listen(serverAfkVoiceProvider(widget.serverId), (was, now) {
      if (now.hasValue && was?.valueOrNull != now.valueOrNull) {
        setState(() => _shown = null);
      }
    });
    final saved = ref.watch(serverAfkVoiceProvider(widget.serverId));
    final channels =
        ref.watch(serverChannelsProvider(widget.serverId)).valueOrNull;
    if (channels == null || (_shown == null && !saved.hasValue)) {
      return const SizedBox.shrink();
    }
    final value = saved.valueOrNull;
    final now = _shown ??
        (room: value?.channelId, minutes: value?.minutes ?? kAfkMinutesDefault);
    // A phone that may not say a channel is NSFW names none, as the channel list above.
    final names = ref.watch(ageGateProvider.select((g) => g.namesMarked));
    final rooms = [
      for (final c in channels.values)
        if (c.channelType == ChannelType.voice && (!c.nsfw || names)) c,
    ]..sort((a, b) => a.name.toLowerCase().compareTo(b.name.toLowerCase()));
    final name =
        rooms.where((c) => c.channelId == now.room).firstOrNull?.name;
    return Column(
      children: [
        SettingsRow(
          title: 'AFK room',
          subtitle: 'Members who are away go to this voice room by themselves. '
              'Nobody is heard in it.',
          info: 'Every microphone in the AFK room is off and nothing is played '
              'there.\n\nSomeone is away when their computer had no input for the '
              'time you pick, and they did not speak, turn on their camera, share '
              'or watch a screen. A game controller may not count as input. Phones and Linux with Wayland cannot tell, so '
              'people there are only moved by hand. Each person can turn it off for '
              'themselves.\n\nYou can also move people by hand from their menu in '
              'a voice room.',
          trailing: Builder(
            builder: (chip) => HollowChip(
              icon: LucideIcons.volume2,
              label: name ?? 'None',
              trailingIcon: LucideIcons.chevronDown,
              semanticLabel: 'AFK room, ${name ?? 'none'}',
              onTap: () => showHollowMenu(
                context: chip,
                anchor: overlayAnchorOf(chip,
                    localOffset: Offset(
                        0, (chip.size?.height ?? 0) + HollowSpacing.xs)),
                builder: (_, _) => [
                  HollowMenuItem(
                    label: 'None',
                    isChecked: name == null,
                    onTap: () => _set(null, now.minutes),
                  ),
                  if (rooms.isNotEmpty) const HollowMenuDivider(),
                  for (final c in rooms)
                    HollowMenuItem(
                      icon: LucideIcons.volume2,
                      label: c.name,
                      isChecked: c.channelId == now.room,
                      onTap: () => _set(c.channelId, now.minutes),
                    ),
                ],
              ),
            ),
          ),
        ),
        if (name != null)
          SettingsChoiceRow<int>(
            title: 'Time away',
            subtitle: 'How long someone is away before they are moved.',
            value: now.minutes,
            options: [
              for (final m in kAfkMinutes) (m, m == 60 ? '1 hour' : '$m min'),
            ],
            onChanged: (m) => _set(now.room, m),
          ),
      ],
    );
  }
}
