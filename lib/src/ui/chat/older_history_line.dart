import 'package:flutter/widgets.dart';

import 'package:hollow/src/core/providers/sync_progress_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_progress_bar.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';

/// The header line's words while a channel's older history arrives in the
/// background, desktop and phone alike.
String olderHistoryLabel(OlderProgress p) => p.loaded > 0
    ? 'Loading older messages, ${p.loaded} so far'
    : 'Loading older messages';

/// What a screen reader says beside the bar's percentage: the bar measures
/// time reached, never a share of the rows.
const olderHistoryBarLabel = 'How far back older messages have loaded';

/// The whole line, desktop and phone alike: the mark, then the words, which
/// ellipsize when the header is narrow.
class OlderHistoryLine extends StatelessWidget {
  final OlderProgress progress;
  const OlderHistoryLine({super.key, required this.progress});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        OlderHistoryMark(progress: progress),
        const SizedBox(width: HollowSpacing.sm),
        Flexible(
          child: Text(
            olderHistoryLabel(progress),
            maxLines: 1,
            softWrap: false,
            overflow: TextOverflow.ellipsis,
            style: HollowTypography.caption.copyWith(
              color: hollow.textSecondary,
              fontFeatures: const [FontFeature.tabularFigures()],
            ),
          ),
        ),
      ],
    );
  }
}

/// The line's mark: how far back the fill has come when the node knows its
/// lowest point, else the spinner. Quiet like the spinner it stands in for.
class OlderHistoryMark extends StatelessWidget {
  final OlderProgress progress;
  const OlderHistoryMark({super.key, required this.progress});

  @override
  Widget build(BuildContext context) {
    final reached = progress.reached;
    if (reached == null) return const HollowSpinner();
    return SizedBox(
      width: HollowProgressBar.inlineWidth,
      child: HollowProgressBar(
        value: reached,
        color: HollowTheme.of(context).textSecondary,
        semanticLabel: olderHistoryBarLabel,
      ),
    );
  }
}
