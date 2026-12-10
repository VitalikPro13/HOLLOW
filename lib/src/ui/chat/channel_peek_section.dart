import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/message_row.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_divider.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';

/// The copy of the peek section (T5).
abstract final class PeekCopy {
  static const divider = "Messages above this line aren't saved on this device.";
  static const nobody =
      'Older messages are on other devices, and none of them is online right now.';
  static const notKept = "Devices online right now don't have messages this old.";
  static const start = 'No older messages.';
  static const cleared = 'Older messages were cleared from this device.';
  static const file = 'File';
  static const tryAgain = 'Try again';
  static const showOlder = 'Show older messages';
  static const pinsNobody =
      'Older pinned messages are on other devices, and none of them is online right now.';
  static String pinsNotAvailable(int n) =>
      n == 1 ? "1 pinned message isn't available on this device." : "$n pinned messages aren't available on this device.";
  static String retention(String? span) =>
      span == null ? "This server doesn't keep older messages." : 'This server keeps messages for $span.';
}

/// The list a channel pane shows with its peek (T5): the peeked rows above the saved
/// ones, or, while the stretch between them is let go, the peeked rows alone. The
/// saved rows are the pane's own display (its freeze cut and albums untouched).
List<ChannelChatMessage> withPeekedRows(
  WidgetRef ref, {
  required String serverId,
  required String channelId,
  required List<ChannelChatMessage> savedDisplay,
  required List<ChannelChatMessage> savedRaw,
  required bool savedAtTop,
}) {
  return composePeek(
    ref.read(channelPeekProvider)[ChannelPeekNotifier.keyOf(serverId, channelId)],
    savedDisplay: savedDisplay,
    savedRaw: savedRaw,
    savedAtTop: savedAtTop,
    blocked: ref.read(blockedUsersProvider),
    identityOf: ref.read(deviceLinkProvider).identityOf,
  );
}

/// [withPeekedRows] without the providers. The section shows only while the saved
/// rows reach the oldest one kept: a trim of the oldest saved rows hides it.
List<ChannelChatMessage> composePeek(
  ChannelPeek? peek, {
  required List<ChannelChatMessage> savedDisplay,
  required List<ChannelChatMessage> savedRaw,
  required bool savedAtTop,
  required Set<String> blocked,
  required String Function(String) identityOf,
}) {
  if (peek == null || peek.rows.isEmpty || !savedAtTop) return savedDisplay;
  final shown = peekDisplayRows(
    peek.rows,
    blocked: blocked,
    identityOf: identityOf,
    savedIds: {for (final m in savedRaw) if (m.messageId != null) m.messageId!},
  );
  if (peek.detached || shown.isEmpty) return peek.detached ? shown : savedDisplay;
  // A late copy saved below the window mark sits among the peeked rows by
  // (timestamp, id), never above rows older than it.
  var below = 0;
  while (below < savedDisplay.length && _rowOrder(savedDisplay[below], shown.last) < 0) {
    below++;
  }
  if (below == 0) return [...shown, ...savedDisplay];
  return [...([...shown, ...savedDisplay.take(below)]..sort(_rowOrder)), ...savedDisplay.skip(below)];
}

int _rowOrder(ChannelChatMessage a, ChannelChatMessage b) {
  final byTime = a.timestamp.compareTo(b.timestamp);
  return byTime != 0 ? byTime : (a.messageId ?? '').compareTo(b.messageId ?? '');
}

/// The line between the peeked rows and the rows this device keeps.
class PeekDivider extends StatelessWidget {
  const PeekDivider({super.key});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Semantics(
      label: PeekCopy.divider,
      excludeSemantics: true,
      child: Padding(
        // The larger bottom gap keeps an unread "New" line on the same boundary apart.
        padding: const EdgeInsets.fromLTRB(MessageRow.horizontalInset, HollowSpacing.sm, MessageRow.horizontalInset, HollowSpacing.lg),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const HollowDivider(),
            const SizedBox(height: HollowSpacing.xs),
            Text(
              PeekCopy.divider,
              textAlign: TextAlign.center,
              style: HollowTypography.caption.copyWith(color: hollow.textSecondary),
            ),
          ],
        ),
      ),
    );
  }
}

/// Where one direction of a peek stands: a delayed spinner while it loads, one line
/// when it ended, "Try again" when nobody could answer. Nothing while idle.
class PeekStatusLine extends ConsumerWidget {
  const PeekStatusLine({super.key, required this.serverId, required this.status, required this.onRetry});

  final String serverId;
  final PeekStatus status;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final String? line = switch (status) {
      PeekStatus.idle || PeekStatus.unavailable || PeekStatus.loading || PeekStatus.done => null,
      PeekStatus.start => PeekCopy.start,
      PeekStatus.boundCleared => PeekCopy.cleared,
      PeekStatus.boundRetention => PeekCopy.retention(_span(ref
          .watch(serverSettingProvider((serverId: serverId, key: 'retention_messages')))
          .valueOrNull)),
      PeekStatus.nobody => PeekCopy.nobody,
      PeekStatus.notKept => PeekCopy.notKept,
    };
    if (status == PeekStatus.loading) {
      return const Padding(
        padding: EdgeInsets.all(HollowSpacing.md),
        child: Center(child: HollowSpinner(delayed: true)),
      );
    }
    if (line == null) return const SizedBox.shrink();
    final retry = status == PeekStatus.nobody || status == PeekStatus.notKept;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: MessageRow.horizontalInset, vertical: HollowSpacing.md),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(line, textAlign: TextAlign.center, style: HollowTypography.caption.copyWith(color: hollow.textSecondary)),
          if (retry) ...[
            const SizedBox(height: HollowSpacing.sm),
            HollowButton(variant: HollowButtonVariant.ghost, compact: true, onPressed: onRetry, child: const Text(PeekCopy.tryAgain)),
          ],
        ],
      ),
    );
  }

  static String? _span(String? policy) => switch (policy) {
        '30d' => '30 days',
        '90d' => '90 days',
        '180d' => '180 days',
        '365d' => '365 days',
        _ => null,
      };
}

/// A peeked row's file: its name and size, or a stub. It has no action at all: the
/// app never learns which file it is.
class PeekedFileLine extends StatelessWidget {
  const PeekedFileLine({super.key, required this.file});

  final PeekedFile file;

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final text = file.named ? '${file.name}, ${_size(file.size)}' : PeekCopy.file;
    return Padding(
      padding: const EdgeInsets.only(left: MessageRow.horizontalInset + kMessageIndent, right: MessageRow.horizontalInset, bottom: HollowSpacing.xs),
      child: Text(text, maxLines: 1, overflow: TextOverflow.ellipsis, style: HollowTypography.caption.copyWith(color: hollow.textTertiary)),
    );
  }

  static String _size(int bytes) {
    if (bytes < 1024) return '$bytes B';
    if (bytes < 1024 * 1024) return '${(bytes / 1024).toStringAsFixed(1)} KB';
    return '${(bytes / (1024 * 1024)).toStringAsFixed(1)} MB';
  }
}

/// One chat row with the peek's pieces around it: the older status above the top
/// row, the divider above the first saved row, a peeked file's line, and, while the
/// stretch below the cache is let go, the divider and the newer status under the
/// newest peeked row. [row] as built when the channel has no peek.
Widget peekRow(
  BuildContext context, {
  required String serverId,
  required ChannelPeek? peek,
  required Set<String> peekIds,
  required List<ChannelChatMessage> messages,
  required int index,
  required Widget row,
  required VoidCallback onOlderAgain,
  required VoidCallback onNewerAgain,
}) {
  if (peek == null) return row;
  final msg = messages[index];
  final peeked = peekIds.contains(msg.messageId);
  final top = <Widget>[
    if (index == 0) PeekStatusLine(serverId: serverId, status: peek.older, onRetry: onOlderAgain),
    if (!peeked &&
        index > 0 &&
        peekIds.contains(messages[index - 1].messageId) &&
        !messages.skip(index + 1).any((m) => peekIds.contains(m.messageId)))
      const PeekDivider(),
  ];
  final file = peeked ? peek.files[msg.messageId] : null;
  final bottom = <Widget>[
    if (file != null) PeekedFileLine(file: file),
    if (peek.detached && index == messages.length - 1) ...[
      const PeekDivider(),
      PeekStatusLine(serverId: serverId, status: peek.newer, onRetry: onNewerAgain),
    ],
  ];
  if (top.isEmpty && bottom.isEmpty) return row;
  return Column(
    mainAxisSize: MainAxisSize.min,
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [...top, row, ...bottom],
  );
}
