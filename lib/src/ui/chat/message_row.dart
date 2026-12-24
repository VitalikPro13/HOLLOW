import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/core/album_grouping.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/core/models/call_record.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/deleted_messages_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/layout_provider.dart';
import 'package:hollow/src/core/providers/link_preview_settings_provider.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_mark.dart';
import 'package:hollow/src/ui/chat/album_bubble.dart';
import 'package:hollow/src/ui/chat/bubble_perf.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';
import 'package:hollow/src/ui/chat/hollow_link_card.dart';
import 'package:hollow/src/ui/chat/hollow_link_utils.dart';
import 'package:hollow/src/ui/chat/link_preview_card.dart';
import 'package:hollow/src/ui/chat/message_text_parser.dart';
import 'package:hollow/src/ui/chat/profile_tap.dart';
import 'package:hollow/src/ui/chat/reaction_bar.dart';
import 'package:hollow/src/ui/components/attachment_image.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_focus_ring.dart';
import 'package:hollow/src/ui/components/hover_scope.dart';
import 'package:hollow/src/ui/components/name_text.dart';
import 'package:hollow/src/ui/components/support_glyph.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Avatar size in a message row; its column is also where a grouped
/// continuation shows its time on hover.
const double kMessageAvatarSize = 36;

/// Everything left of a message's text: the avatar column and its gap.
const double kMessageIndent = kMessageAvatarSize + HollowSpacing.md;

/// The compact display's time column at text scale 1, wide enough for `23:59`
/// in mono; it grows with the text scale so every row's time stays readable.
const double _kCompactTimeWidth = 40;

double _compactTimeWidth(BuildContext context) {
  final size = HollowTypography.monoSmall.fontSize!;
  return _kCompactTimeWidth *
      MediaQuery.textScalerOf(context).scale(size) /
      size;
}

/// The compact display's widest name before it ellipsizes.
const double _kCompactNameWidth = 160;

/// The one message row, for DMs, channels and the archive.
///
/// [serverId] makes it a channel row: the sender resolves to their MASTER
/// with their server nickname, and mentions resolve against the members.
/// [showHeader] is false for a grouped continuation, which drops the avatar,
/// name and time (the time comes back on hover, in the avatar column).
class MessageRow extends ConsumerWidget {
  /// The row's own inset on each side; a preview outside a chat list bleeds
  /// it back (`HollowBleed`) to sit on the surrounding text edge.
  static const double horizontalInset = HollowSpacing.lg;

  final String? messageId;
  final String senderId;
  final bool isMe;
  final String text;
  final DateTime timestamp;
  final DateTime? editedAt;
  final String? replyToMid;
  final Map<String, List<String>> reactions;
  final FileAttachment? fileAttachment;
  final network_api.LinkPreviewRef? linkPreview;
  final String? serverId;

  /// The server a file belongs to in a channel message not drawn as a channel
  /// row; [serverId] otherwise.
  final String? fileServerId;
  final bool showHeader;
  final String? replyToSenderId;
  final String? replyToSenderName;
  final String? replyToText;
  final String? replyToImagePath;
  final bool isHighlighted;
  final bool isMentioned;
  final VoidCallback? onReplyTap;
  final void Function(String emoji)? onToggleReaction;

  /// This message and its neighbour are BOTH sticker-only and grouped, so the
  /// seam is drawn continuous and a run becomes one tall image (see
  /// [stickerTilingFor]).
  final bool tileWithPrev;
  final bool tileWithNext;

  /// Every item of the album this message anchors, itself first. Null for a
  /// message that renders on its own.
  final List<AlbumItem>? album;

  const MessageRow({
    super.key,
    required this.messageId,
    required this.senderId,
    required this.isMe,
    required this.text,
    required this.timestamp,
    required this.editedAt,
    required this.replyToMid,
    required this.reactions,
    required this.fileAttachment,
    required this.linkPreview,
    required this.showHeader,
    this.serverId,
    this.fileServerId,
    this.replyToSenderId,
    this.replyToSenderName,
    this.replyToText,
    this.replyToImagePath,
    this.isHighlighted = false,
    this.isMentioned = false,
    this.onReplyTap,
    this.onToggleReaction,
    this.tileWithPrev = false,
    this.tileWithNext = false,
    this.album,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final links = ref.watch(deviceLinkProvider);
    final localPeerId = ref.watch(identityProvider).peerId ?? '';
    // A sender may be a per-DEVICE id: older rows predate the Rust resolve.
    // Everything keys on the MASTER, and watching keeps the row live when the
    // link arrives late.
    final sender = links.identityOf(senderId);
    final serverId = this.serverId;
    final profile = ref.watch(profileProvider.select((p) => p[sender]));
    final nickname = serverId == null
        ? null
        : ref.watch(
            serverNicknamesProvider(serverId).select((n) => n[sender]));
    final senderName = serverId == null
        ? displayNameForPeer(profile, sender)
        : serverDisplayNameForPeer(profile, sender, nickname: nickname ?? '');
    final tapNickname = (nickname?.isNotEmpty ?? false) ? nickname : null;
    final memberNames =
        serverId == null ? null : ref.watch(serverMemberNamesProvider(serverId));

    final time = _clock(timestamp);
    final replyMid = replyToMid;
    final replyDeleted = replyMid != null &&
        replyToText == null &&
        ref.watch(deletedMessagesProvider.select((d) => d.contains(replyMid)));
    final reply = replyDeleted
        ? _deletedReply(hollow)
        : _buildReply(ref, hollow, links.identityOf(localPeerId), links);

    // A file placeholder carries no text of its own. An album shows its
    // caption whichever item carries it.
    final albumItems = album;
    final shownText = albumItems == null
        ? text
        : albumCaption([for (final i in albumItems) i.text]);
    final isFileOnly = fileAttachment != null &&
        (shownText.isEmpty || shownText.startsWith('[file:'));

    // Cheap gate first: no per-row RegExp compile or full-text scan for the
    // overwhelmingly common no-link message.
    final hollowLinks = mightContainHollowLinks(shownText)
        ? extractHollowLinks(shownText.replaceAll(codeBlockRegex, ''))
        : const <HollowLink>[];

    final body = <Widget>[
      ?reply,
      if (!isFileOnly)
        buildMessageText(
          shownText,
          context,
          memberNames: memberNames,
          tiling: (top: tileWithPrev, bottom: tileWithNext),
          suffixSpans: editedAt != null
              ? [
                  TextSpan(
                    text: ' (edited)',
                    style: HollowTypography.caption
                        .copyWith(color: hollow.textTertiary),
                  ),
                ]
              : null,
        ),
      if (linkPreview != null && ref.watch(showLinkPreviewsProvider))
        _attached(LinkPreviewCard(preview: linkPreview!, messageId: messageId)),
      for (final link in hollowLinks.take(3)) _attached(HollowLinkCard(link: link)),
      if (albumItems != null)
        _attached(AlbumBubble(
            items: albumItems, serverId: fileServerId ?? serverId))
      else if (fileAttachment != null)
        _attached(FileAttachmentWidget(
          attachment: fileAttachment!,
          messageId: messageId,
          senderId: sender,
          timestampMs: timestamp.millisecondsSinceEpoch,
          isMine: isMe,
          serverId: fileServerId ?? serverId,
        )),
      if (reactions.isNotEmpty)
        ReactionBar(
          reactions: reactions,
          localPeerId: localPeerId,
          onToggleReaction: onToggleReaction,
        ),
    ];

    final wash = isHighlighted || isMentioned
        ? BoxDecoration(color: hollow.accent.withValues(alpha: 0.08))
        : null;

    Widget toProfile(Widget child) => ProfileTapTarget(
          peerId: sender,
          nickname: tapNickname,
          serverId: serverId,
          child: child,
        );
    final namePaint = ref.personNamePaint(sender, hollow, isSelf: isMe);
    final nameStyle =
        (isTouchForm ? HollowTypography.bodyTouch : HollowTypography.body)
            .copyWith(fontWeight: FontWeight.w600);

    if (ref.watch(messageDisplayProvider) == MessageDisplay.compact) {
      // Every row carries its own time and name, so a grouped run reads the
      // same as the first line of it.
      return AnimatedContainer(
        duration: HollowDurations.normal,
        curve: HollowCurves.subtle,
        decoration: wash,
        padding: const EdgeInsets.symmetric(
          horizontal: horizontalInset,
          vertical: HollowSpacing.xxs,
        ),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.baseline,
          textBaseline: TextBaseline.alphabetic,
          children: [
            MessageTimeLabel(time, width: _compactTimeWidth(context)),
            const SizedBox(width: HollowSpacing.sm),
            ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: _kCompactNameWidth),
              child: toProfile(NameText(
                senderName,
                paint: namePaint,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: nameStyle,
              )),
            ),
            const SizedBox(width: HollowSpacing.sm),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: body,
              ),
            ),
          ],
        ),
      );
    }

    if (!showHeader) {
      // A tiled seam drops the row padding on that side, and the block asset
      // drops its own to match.
      return AnimatedContainer(
        duration: HollowDurations.normal,
        curve: HollowCurves.subtle,
        decoration: wash,
        padding: EdgeInsets.only(
          top: tileWithPrev ? 0 : HollowSpacing.xxs,
          bottom: tileWithNext ? 0 : HollowSpacing.xxs,
          left: horizontalInset,
          right: horizontalInset,
        ),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            _HoverTime(time),
            const SizedBox(width: HollowSpacing.md),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: body,
              ),
            ),
          ],
        ),
      );
    }

    return AnimatedContainer(
      duration: HollowDurations.normal,
      curve: HollowCurves.subtle,
      decoration: wash,
      padding: EdgeInsets.only(
        top: HollowSpacing.xs,
        // A group header starts the run, so it never tiles upward.
        bottom: tileWithNext ? 0 : HollowSpacing.xxs,
        left: horizontalInset,
        right: horizontalInset,
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            padding: const EdgeInsets.only(top: HollowSpacing.xxs),
            child: toProfile(
                HollowAvatar(peerId: sender, size: kMessageAvatarSize)),
          ),
          const SizedBox(width: HollowSpacing.md),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  crossAxisAlignment: CrossAxisAlignment.baseline,
                  textBaseline: TextBaseline.alphabetic,
                  children: [
                    Flexible(
                      child: toProfile(NameText(
                        senderName,
                        paint: namePaint,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: nameStyle,
                      )),
                    ),
                    // Opt-in by the holder, a shrunk box for everyone else.
                    SupportNameGlyph(peerId: sender),
                    const SizedBox(width: HollowSpacing.sm),
                    Text(time, style: _timeStyle(hollow)),
                  ],
                ),
                ...body,
              ],
            ),
          ),
        ],
      ),
    );
  }

  /// The quote of a reply whose original was deleted: faded, and nothing to jump to.
  Widget _deletedReply(HollowTheme hollow) => Padding(
        padding: const EdgeInsets.only(bottom: HollowSpacing.xxs),
        child: Row(
          children: [
            Icon(LucideIcons.reply, size: 14, color: hollow.textTertiary),
            const SizedBox(width: HollowSpacing.xs),
            Flexible(
              child: Text(
                'Deleted message',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: HollowTypography.bodySmall
                    .copyWith(color: hollow.textTertiary),
              ),
            ),
          ],
        ),
      );

  /// One line above the message: who it answers and what they said.
  Widget? _buildReply(
      WidgetRef ref, HollowTheme hollow, String me, DeviceLinkState links) {
    final replyText = replyToText;
    if (replyToMid == null || replyText == null) return null;
    final replySender =
        replyToSenderId == null ? null : links.identityOf(replyToSenderId!);
    final namePaint = replySender == null
        ? NamePaint([hollow.textSecondary])
        : ref.personNamePaint(replySender, hollow, isSelf: replySender == me);
    final image = replyToImagePath;
    final line = Row(
      children: [
        Icon(LucideIcons.reply, size: 14, color: hollow.textTertiary),
        const SizedBox(width: HollowSpacing.xs),
        if (replyToSenderName != null) ...[
          NameText(
            replyToSenderName!,
            paint: namePaint,
            style: HollowTypography.bodySmall
                .copyWith(fontWeight: FontWeight.w600),
          ),
          const SizedBox(width: HollowSpacing.xs),
        ],
        Flexible(
          child: Text(
            replyText,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: HollowTypography.bodySmall
                .copyWith(color: hollow.textSecondary),
          ),
        ),
        if (image != null && cachedFileExists(image)) ...[
          const SizedBox(width: HollowSpacing.xs),
          ClipRRect(
            borderRadius: BorderRadius.circular(hollow.radiusXs),
            child: AttachmentImage(
              path: image,
              animated: image.toLowerCase().endsWith('.gif'),
              width: HollowSpacing.lg,
              height: HollowSpacing.lg,
              fit: BoxFit.cover,
            ),
          ),
        ],
      ],
    );
    final tap = onReplyTap;
    return Padding(
      padding: const EdgeInsets.only(bottom: HollowSpacing.xxs),
      child: tap == null
          ? line
          : HollowFocusRing(
              onActivate: tap,
              borderRadius: BorderRadius.circular(hollow.radiusXs),
              child: MouseRegion(
                cursor: SystemMouseCursors.click,
                child: GestureDetector(onTap: tap, child: line),
              ),
            ),
    );
  }
}

/// Space between the text and what hangs under it (a card, a file, a link).
Widget _attached(Widget child) => Padding(
      padding: const EdgeInsets.only(top: HollowSpacing.xs),
      child: child,
    );

String _clock(DateTime t) =>
    '${t.hour.toString().padLeft(2, '0')}:${t.minute.toString().padLeft(2, '0')}';

TextStyle _timeStyle(HollowTheme hollow) => HollowTypography.monoSmall.copyWith(
      color: hollow.textTertiary,
      fontFeatures: const [FontFeature.tabularFigures()],
    );

/// A grouped continuation's time in the avatar column, shown only while its
/// row is hovered.
class _HoverTime extends StatelessWidget {
  final String time;
  const _HoverTime(this.time);

  @override
  Widget build(BuildContext context) {
    if (HoverScope.maybeOf(context) != true) {
      return const SizedBox(width: kMessageAvatarSize);
    }
    return Padding(
      padding: const EdgeInsets.only(top: HollowSpacing.xxs),
      child: MessageTimeLabel(time, width: kMessageAvatarSize),
    );
  }
}

/// A time in a fixed column, right-aligned on ONE line at any text or
/// interface scale (#108): when it does not fit it shrinks, never wraps or
/// spills into the message.
class MessageTimeLabel extends StatelessWidget {
  final String time;
  final double width;
  const MessageTimeLabel(this.time, {super.key, required this.width});

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: width,
      child: FittedBox(
        fit: BoxFit.scaleDown,
        alignment: AlignmentDirectional.centerEnd,
        child: Text(
          time,
          maxLines: 1,
          softWrap: false,
          style: _timeStyle(HollowTheme.of(context)),
        ),
      ),
    );
  }
}

/// A DM call in the conversation, "Voice call, 4 minutes" at the time it rang:
/// a quiet line in the message column, never a message. It carries no hover
/// bar, no menu and no unread weight.
class CallRecordRow extends ConsumerWidget {
  final DmCallRecord record;

  const CallRecordRow({super.key, required this.record});

  IconData get _icon {
    if (record.video && record.outcome == CallOutcome.answered) {
      return LucideIcons.video;
    }
    return switch (record.outcome) {
      CallOutcome.answered =>
        record.outgoing ? LucideIcons.phoneOutgoing : LucideIcons.phoneIncoming,
      CallOutcome.missed => LucideIcons.phoneMissed,
      CallOutcome.declined ||
      CallOutcome.cancelled ||
      CallOutcome.unanswered ||
      CallOutcome.failed =>
        LucideIcons.phoneOff,
      CallOutcome.unknown => LucideIcons.phone,
    };
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final time = _clock(record.startedAt);
    final text = Text(
      record.label,
      maxLines: 1,
      overflow: TextOverflow.ellipsis,
      style: HollowTypography.bodySmall.copyWith(color: hollow.textTertiary),
    );
    final icon = Icon(_icon, size: 14, color: hollow.textTertiary);
    final compact =
        ref.watch(messageDisplayProvider) == MessageDisplay.compact;
    return Semantics(
      container: true,
      label: '${record.label}, $time',
      child: ExcludeSemantics(
        child: Padding(
          padding: const EdgeInsets.symmetric(
            horizontal: HollowSpacing.lg,
            vertical: HollowSpacing.xs,
          ),
          child: compact
              ? Row(
                  children: [
                    MessageTimeLabel(time,
                        width: _compactTimeWidth(context)),
                    const SizedBox(width: HollowSpacing.sm),
                    icon,
                    const SizedBox(width: HollowSpacing.xs),
                    Flexible(child: text),
                  ],
                )
              : Row(
                  children: [
                    SizedBox(
                      width: kMessageAvatarSize,
                      child: Align(alignment: Alignment.center, child: icon),
                    ),
                    const SizedBox(width: HollowSpacing.md),
                    Flexible(child: text),
                    const SizedBox(width: HollowSpacing.sm),
                    Text(time, style: _timeStyle(hollow)),
                  ],
                ),
        ),
      ),
    );
  }
}

/// The name Hollow's own notes go by.
const kHollowNoteName = 'Hollow';

/// A message from Hollow itself in a DM's timeline (a friend's storage node
/// offer): the Hollow mark for an avatar and "Hollow" for a name, with no
/// profile to open, placed by time like a call line. [body] is what it says
/// and asks.
class HollowNoteRow extends ConsumerWidget {
  final DateTime timestamp;

  /// The whole note for a screen reader, its controls aside.
  final String semanticLabel;
  final Widget body;

  const HollowNoteRow({
    super.key,
    required this.timestamp,
    required this.semanticLabel,
    required this.body,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final time = _clock(timestamp);
    final nameStyle =
        (isTouchForm ? HollowTypography.bodyTouch : HollowTypography.body)
            .copyWith(fontWeight: FontWeight.w600, color: hollow.textPrimary);
    final compact =
        ref.watch(messageDisplayProvider) == MessageDisplay.compact;
    final header = Row(
      crossAxisAlignment: CrossAxisAlignment.baseline,
      textBaseline: TextBaseline.alphabetic,
      children: [
        if (compact) ...[
          MessageTimeLabel(time, width: _compactTimeWidth(context)),
          const SizedBox(width: HollowSpacing.sm),
        ],
        Text(kHollowNoteName, style: nameStyle),
        if (!compact) ...[
          const SizedBox(width: HollowSpacing.sm),
          Text(time, style: _timeStyle(hollow)),
        ],
      ],
    );
    return Semantics(
      container: true,
      label: '$kHollowNoteName, $time. $semanticLabel',
      child: Padding(
        padding: const EdgeInsets.fromLTRB(
          MessageRow.horizontalInset,
          HollowSpacing.sm,
          MessageRow.horizontalInset,
          HollowSpacing.xs,
        ),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (!compact) ...[
              Padding(
                padding: const EdgeInsets.only(top: HollowSpacing.xxs),
                child: ExcludeSemantics(
                  child: Container(
                    width: kMessageAvatarSize,
                    height: kMessageAvatarSize,
                    decoration: BoxDecoration(
                      color: hollow.elevated,
                      borderRadius: BorderRadius.circular(hollow.radiusMd),
                    ),
                    alignment: Alignment.center,
                    child: HollowMark(
                      size: kMessageAvatarSize / 2,
                      color: hollow.textSecondary,
                    ),
                  ),
                ),
              ),
              const SizedBox(width: HollowSpacing.md),
            ],
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: [ExcludeSemantics(child: header), body],
              ),
            ),
          ],
        ),
      ),
    );
  }
}
