import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/no_turn_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/call/call_stage_data.dart';
import 'package:hollow/src/ui/dialogs/no_turn_dialog.dart'
    show kNoTurnAlwaysRelayText;
import 'package:lucide_icons_flutter/lucide_icons.dart';

const kNoTurnNoticeText =
    "This relay has no TURN server, so people who aren't your friends can't "
    'connect with you unless you both allow direct connections in Security '
    'settings.';

/// The line once WE allowed direct connections: the other side still decides.
const kNoTurnTheyAllowText =
    "This relay has no TURN server, so people who aren't your friends can't "
    'connect with you unless they allow direct connections in their Security '
    'settings too.';

String noTurnLineText(NoTurnLine line) => switch (line) {
      NoTurnLine.nonFriends => kNoTurnNoticeText,
      NoTurnLine.nonFriendsTheyAllow => kNoTurnTheyAllowText,
      NoTurnLine.alwaysRelay => kNoTurnAlwaysRelayText,
    };

/// The one line a room or meeting shows while someone in it cannot connect
/// because the relay has no TURN server. Nothing at all otherwise, so it costs
/// no layout on an ordinary relay or with only friends present. Never on a DM
/// call: those only reach friends, and the person there is keyed by master.
class NoTurnNotice extends ConsumerWidget {
  /// The room's people; their ids are DEVICE ids (a master would read as a
  /// stranger, G1).
  final List<CallPerson> people;

  /// Around the line when it shows.
  final EdgeInsets padding;

  /// Centred over a stage whose tiles and bar are centred (desktop).
  final bool center;

  const NoTurnNotice({
    super.key,
    required this.people,
    this.padding = EdgeInsets.zero,
    this.center = false,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final key = noTurnPeersKey([
      for (final p in people)
        if (!p.isSelf) p.id,
    ]);
    final line = ref.watch(noTurnLineProvider(key));
    if (line == null) return const SizedBox.shrink();
    final text = noTurnLineText(line);
    final hollow = HollowTheme.of(context);
    return Padding(
      key: const ValueKey('no-turn-notice'),
      padding: padding,
      child: Semantics(
        container: true,
        label: text,
        child: ExcludeSemantics(
          child: Row(
            mainAxisAlignment:
                center ? MainAxisAlignment.center : MainAxisAlignment.start,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Padding(
                // Level with the first line's x-height.
                padding: const EdgeInsets.only(top: HollowSpacing.xxs),
                child: Icon(LucideIcons.triangleAlert,
                    size: 14, color: hollow.warning),
              ),
              const SizedBox(width: HollowSpacing.xs),
              Flexible(
                child: Text(
                  text,
                  style: HollowTypography.bodySmall
                      .copyWith(color: hollow.textSecondary),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
