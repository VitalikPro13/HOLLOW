import 'package:flutter/material.dart';
import 'package:hollow/src/core/models/history_statement.dart';
import 'package:hollow/src/core/time_labels.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_skeleton.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// What the Archive says about this device's own copy of a channel that lacks
/// its start. Rows older than the date can still be listed under it (a slow
/// clock's post, an early page of the fill), so it never says they are absent.
String localHistoryText(HistoryStatement s) {
  final from = s.from;
  if (from == null) {
    return switch (s.reason) {
      HistoryReason.cleared =>
        'Older messages were cleared from this device, so some may be missing.',
      HistoryReason.joinedLater => "Older messages haven't all arrived on this "
          'device yet, so some may be missing.',
      HistoryReason.window =>
        'This device keeps only recent messages here, so older ones may be '
            'missing.',
      HistoryReason.retention =>
        'This server keeps only recent messages, so older ones may be missing.',
      HistoryReason.other => "This device doesn't hold "
          'this channel from its start, so some older messages may be missing.',
    };
  }
  final held = 'This device holds this channel from ${dateWithYearLabel(from)} on.';
  return switch (s.reason) {
    HistoryReason.cleared =>
      '$held Older messages were cleared here, so some may be missing.',
    HistoryReason.joinedLater =>
      "$held Older messages haven't all arrived yet, so some may be missing.",
    HistoryReason.window ||
    HistoryReason.retention ||
    HistoryReason.other =>
      '$held Older messages may be missing.',
  };
}

/// The line a check adds: the date this device compared the channel with one
/// other member's copy, and, when the comparison started after the oldest
/// message shown ([oldestShown]), the date it started from.
String checkLineText(HistoryCheck c, DateTime? oldestShown) {
  final on = "Checked against one member's copy on ${dateWithYearLabel(c.at)}";
  if (oldestShown == null || !c.from.isAfter(oldestShown)) return '$on.';
  return '$on, for messages from ${dateWithYearLabel(c.from)} on.';
}

/// A viewer's notices as one line: where the history begins, then the check.
String? historyNotices(String? history, String? check) {
  final parts = [?history, ?check];
  return parts.isEmpty ? null : parts.join(' ');
}

/// What an imported archive's viewer says about the history it states. It is
/// the claim of whoever exported it, never something this device checked.
String importedHistoryText(HistoryStatement s) {
  final from = s.from;
  if (from == null) {
    return switch (s.reason) {
      HistoryReason.cleared => 'This archive says older messages in this '
          'channel were cleared from the device that made it, so they may be '
          'missing.',
      HistoryReason.joinedLater => "This archive says older messages in this "
          "channel hadn't reached the device that made it, so they may be "
          'missing.',
      HistoryReason.window ||
      HistoryReason.retention ||
      HistoryReason.other =>
        "This archive says the device that made it didn't hold this channel "
            'from its start, so older messages may be missing.',
    };
  }
  final held = 'This archive says the device that made it held this channel '
      'from ${dateWithYearLabel(from)} on';
  return switch (s.reason) {
    HistoryReason.cleared =>
      '$held, as older messages had been cleared there. Earlier messages may '
          'be missing.',
    HistoryReason.joinedLater =>
      "$held, as older messages hadn't reached that device yet. Earlier "
          'messages may be missing.',
    HistoryReason.window ||
    HistoryReason.retention ||
    HistoryReason.other =>
      '$held. Earlier messages may be missing.',
  };
}

/// The export dialog's notice for one channel this device lacks the start of.
String channelExportNoticeText(HistoryStatement s) {
  final from = s.from;
  if (from == null) {
    return switch (s.reason) {
      HistoryReason.cleared => 'Older messages in this channel were cleared '
          'from this device, so the archive may be missing some.',
      HistoryReason.joinedLater => "Older messages in this channel haven't all "
          'arrived on this device yet, so the archive may be missing some.',
      HistoryReason.window ||
      HistoryReason.retention ||
      HistoryReason.other =>
        "This device doesn't hold this channel from its start, so the archive "
            'may be missing older messages.',
    };
  }
  final held = 'This device holds this channel from ${dateWithYearLabel(from)} on.';
  return switch (s.reason) {
    HistoryReason.cleared =>
      '$held Older messages were cleared here, so the archive may be missing '
          'some.',
    HistoryReason.joinedLater =>
      "$held Older messages haven't all arrived yet, so the archive may be "
          'missing some.',
    HistoryReason.window ||
    HistoryReason.retention ||
    HistoryReason.other =>
      '$held The archive may be missing older messages.',
  };
}

/// The export dialog's notice for one channel whose start this device could not
/// read: never taken as held whole.
const channelExportUnknownText = "Couldn't check where this channel's history "
    'begins on this device, so the archive may be missing older messages.';

/// The export dialog's notice for a server export, naming the channels this
/// device lacks the start of (a few, then a count).
String serverExportNoticeText(List<String> channelNames) {
  final names = channelNames.map((n) => '#$n').toList();
  final String listed;
  if (names.length <= 3) {
    listed = names.length == 1
        ? names.first
        : '${names.take(names.length - 1).join(', ')} and ${names.last}';
  } else {
    listed = '${names.take(2).join(', ')} and ${names.length - 2} more';
  }
  final one = names.length == 1;
  return "This device doesn't hold $listed from the start, so the archive may "
      'be missing older messages there. The archive notes where '
      '${one ? 'it begins' : 'each one begins'}.';
}

/// One quiet strip under a viewer's header saying where the shown history of a
/// channel begins. Shown only when it does not begin at the channel's start.
class ArchiveHistoryBanner extends StatelessWidget {
  final String text;

  const ArchiveHistoryBanner({super.key, required this.text});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.symmetric(
          horizontal: HollowSpacing.lg, vertical: HollowSpacing.sm),
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: hollow.border)),
      ),
      child: HistoryNoticeRow(text: text),
    );
  }
}

/// The history notice itself: the banner's content and the export dialog's
/// notice. With no [text] yet it holds the place of one line, so the read
/// answering moves nothing below it.
class HistoryNoticeRow extends StatelessWidget {
  final String? text;

  const HistoryNoticeRow({super.key, required this.text});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final style = HollowTypography.bodySmall.copyWith(color: hollow.textSecondary);
    final text = this.text;
    return Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Icon(LucideIcons.history, size: 16, color: hollow.textSecondary),
        const SizedBox(width: HollowSpacing.sm),
        Expanded(
          child: text == null
              ? Stack(
                  alignment: Alignment.centerLeft,
                  children: [
                    Text(' ', style: style),
                    const FractionallySizedBox(
                      widthFactor: 0.6,
                      child: HollowSkeleton(height: HollowSpacing.md),
                    ),
                  ],
                )
              : Text(text, style: style),
        ),
      ],
    );
  }
}
