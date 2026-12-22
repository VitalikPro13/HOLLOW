import 'package:flutter/material.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';

/// What a badge is saying. The kind picks the colour; it never picks a shape,
/// a size or a radius, because those are the same for every badge.
/// [successSoft] is good but not best (a calmer green beside [success]).
enum HollowBadgeKind { neutral, accent, success, successSoft, warning, error, mono }

/// A static statement of fact: a kind, a count, a status, a role.
///
/// **A badge is never clickable.** If it responds to a tap it is a
/// [HollowChip]. That is the whole distinction, and it is why the 46 local
/// chip, pill, tag and badge classes collapse into these two.
///
/// [HollowBadgeKind.mono] is the console voice, for the short ids and hashes
/// the protocol produces.
class HollowBadge extends StatelessWidget {
  final String label;
  final HollowBadgeKind kind;

  /// Only when it carries meaning the word does not. Rendered at 14.
  final IconData? icon;

  /// A glyph that is not an [IconData], such as a platform logo. Sized by the
  /// caller at 14; wins over [icon].
  final Widget? leading;

  /// The word ends in an ellipsis when the badge gets less than its width.
  /// Only where that width is bounded: a badge is never scaled to fit.
  final bool ellipsize;

  const HollowBadge(
    this.label, {
    super.key,
    this.kind = HollowBadgeKind.neutral,
    this.icon,
    this.leading,
    this.ellipsize = false,
  });

  /// The height every badge draws at under [context]'s text scale, for a line
  /// that must keep one height whether a badge is on it or not.
  static double heightOf(BuildContext context, {bool mono = false}) {
    final painter = TextPainter(
      text: TextSpan(
          text: '0',
          style: mono ? HollowTypography.monoSmall : HollowTypography.micro),
      textScaler: MediaQuery.textScalerOf(context),
      textDirection: TextDirection.ltr,
      maxLines: 1,
    )..layout();
    final text = painter.height;
    painter.dispose();
    return (text > _iconSize ? text : _iconSize) + 2 * HollowSpacing.xxs;
  }

  /// The width a badge saying [label] with no icon draws at under [context]'s
  /// text scale.
  static double plainWidthOf(BuildContext context, String label) {
    final painter = TextPainter(
      text: TextSpan(
          text: label,
          style: HollowTypography.micro
              .copyWith(fontFeatures: const [FontFeature.tabularFigures()])),
      textScaler: MediaQuery.textScalerOf(context),
      textDirection: TextDirection.ltr,
      maxLines: 1,
    )..layout();
    final width = painter.width;
    painter.dispose();
    return width + 2 * HollowSpacing.xs;
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final foreground = _foreground(hollow);
    final style = (kind == HollowBadgeKind.mono
            ? HollowTypography.monoSmall
            : HollowTypography.micro)
        .copyWith(
      color: foreground,
      // A badge is usually a count, and a count changes in place.
      fontFeatures: const [FontFeature.tabularFigures()],
    );

    return Container(
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.xs,
        vertical: HollowSpacing.xxs,
      ),
      decoration: BoxDecoration(
        color: _fill(hollow, foreground),
        borderRadius: BorderRadius.circular(hollow.radiusXs),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (leading != null || icon != null) ...[
            leading ?? Icon(icon, size: _iconSize, color: foreground),
            const SizedBox(width: HollowSpacing.xs),
          ],
          if (ellipsize)
            Flexible(
              child: Text(label,
                  maxLines: 1,
                  softWrap: false,
                  overflow: TextOverflow.ellipsis,
                  style: style),
            )
          else
            Text(label, style: style),
        ],
      ),
    );
  }

  Color _foreground(HollowTheme hollow) => switch (kind) {
        HollowBadgeKind.neutral => hollow.textSecondary,
        HollowBadgeKind.mono => hollow.textSecondary,
        HollowBadgeKind.accent => hollow.accentText,
        HollowBadgeKind.success => hollow.success,
        HollowBadgeKind.successSoft => hollow.successSoft,
        HollowBadgeKind.warning => hollow.warning,
        HollowBadgeKind.error => hollow.error,
      };

  /// Neutral sits on the raised surface; a semantic kind sits on a wash of its
  /// own colour, so the badge still reads without relying on colour alone.
  Color _fill(HollowTheme hollow, Color foreground) => switch (kind) {
        HollowBadgeKind.neutral || HollowBadgeKind.mono => hollow.elevated,
        _ => foreground.withValues(alpha: _wash),
      };
}

const double _iconSize = 14;
const double _wash = 0.14;
