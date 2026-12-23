import 'package:flutter/widgets.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';

/// The one trace of channels this device hides as NSFW: a quiet line under a
/// channel list, which opens the setting.
class HiddenChannelsLine extends StatelessWidget {
  final int count;
  final VoidCallback onTap;

  /// Row metrics of the list it closes: a computer's sidebar, else a phone's.
  final bool compact;

  const HiddenChannelsLine(
      {super.key,
      required this.count,
      required this.onTap,
      this.compact = false});

  static String text(int count) =>
      count == 1 ? '1 NSFW channel hidden' : '$count NSFW channels hidden';

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Padding(
      padding: compact
          ? const EdgeInsets.fromLTRB(
              HollowSpacing.sm, HollowSpacing.sm, HollowSpacing.sm, 0)
          : const EdgeInsets.only(top: HollowSpacing.sm),
      child: HollowPressable(
        onTap: onTap,
        subtle: true,
        semanticLabel: '${text(count)}. Open the setting',
        borderRadius: BorderRadius.circular(hollow.radiusMd),
        padding: EdgeInsets.symmetric(
            horizontal: HollowSpacing.sm,
            vertical: compact ? HollowSpacing.xs : HollowSpacing.md),
        child: Text(
          text(count),
          style:
              HollowTypography.bodySmall.copyWith(color: hollow.textSecondary),
        ),
      ),
    );
  }
}
