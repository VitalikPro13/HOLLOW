import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/pinned_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/core/time_labels.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/channel_peek_section.dart' show PeekCopy;
import 'package:hollow/src/ui/chat/chat_pane_shared.dart' show gifAwareImage;
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_divider.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_list_row.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/leaves_with_channel.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:hollow/src/ui/components/name_text.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The pinned messages of one channel that are loaded in [messages], newest
/// first, and how many pins are not loaded (older than the loaded history).
/// A loaded pin by an author [hiddenAuthor] names (someone we blocked) is
/// neither listed nor counted as missing.
({List<ChannelChatMessage> loaded, int missing}) resolvePinnedMessages(
    List<String> pinnedIds, List<ChannelChatMessage> messages,
    {bool Function(String senderId)? hiddenAuthor}) {
  final byId = {
    for (final m in messages)
      if (m.messageId != null) m.messageId!: m,
  };
  final found = [
    for (final id in pinnedIds)
      if (byId[id] != null) byId[id]!,
  ];
  final loaded = [
    for (final m in found)
      if (hiddenAuthor == null || !hiddenAuthor(m.senderId)) m,
  ]..sort((a, b) => b.timestamp.compareTo(a.timestamp));
  return (loaded: loaded, missing: pinnedIds.length - found.length);
}

/// How many pins the header shows for a `server:channel` [key]: every pin
/// except loaded ones by someone we blocked, so it matches the list it opens.
final shownPinCountProvider =
    Provider.autoDispose.family<int, String>((ref, key) {
  final pinnedIds = ref.watch(pinnedProvider)[key] ?? const <String>[];
  if (pinnedIds.isEmpty) return 0;
  final blocked = ref.watch(blockedUsersProvider);
  if (blocked.isEmpty) return pinnedIds.length;
  final links = ref.watch(deviceLinkProvider);
  final messages =
      ref.watch(channelChatProvider.select((m) => m[key])) ?? const [];
  final resolved = resolvePinnedMessages(pinnedIds, messages,
      hiddenAuthor: (id) => blocked.contains(links.identityOf(id)));
  return resolved.loaded.length + resolved.missing;
});

/// How the pins panel reads the pins this device keeps (the node's verdict); tests
/// replace it.
final pinnedReadProvider = Provider<Future<PinnedRead?> Function(String serverId, String channelId)>(
    (ref) => (sid, cid) => ref.read(channelChatProvider.notifier).pinnedRows(sid, cid));

/// The line that owns up to pins the list cannot show yet.
String pinnedMissingLine(int missing) => missing == 1
    ? '1 more pinned message is further back in this channel.'
    : '$missing more pinned messages are further back in this channel.';

/// A channel's pinned messages: a dialog on desktop, a sheet on a phone
/// ([touch]). Tapping a row closes the list and calls [onJump] with that
/// message's id. [preview] is the row's text, so an album reads as the
/// whole album. Whoever may pin in the channel can unpin from a row.
void showPinnedMessages(
  BuildContext context, {
  required String serverId,
  required String channelId,
  required List<String> pinnedIds,
  required String Function(ChannelChatMessage msg) preview,
  required void Function(String messageId) onJump,
  bool touch = false,
}) {
  final container = ProviderScope.containerOf(context, listen: false);

  Widget list(BuildContext listContext) => LeavesWithChannel(
      serverId: serverId,
      channelId: channelId,
      child: _PinnedList(
        serverId: serverId,
        channelId: channelId,
        pinnedIds: pinnedIds,
        preview: preview,
        touch: touch,
        onTap: (id) {
          Navigator.of(listContext).pop();
          // A pinned post past the window: its island first, above the oldest saved
          // rows, so scrolling down meets them with no gap.
          if (container.read(channelPeekProvider.notifier).jumpToPeeked(serverId, channelId, id)) {
            container.read(channelChatProvider.notifier).jumpToOldest(serverId, channelId).then((_) {
              WidgetsBinding.instance.addPostFrameCallback((_) => onJump(id));
            });
            return;
          }
          onJump(id);
        },
      ));

  if (touch) {
    showHollowSheet(
      context: context,
      scrollControlled: true,
      maxHeightFactor: 0.8,
      builder: (sheetContext) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            const HollowSheetTitle('Pinned messages'),
            Flexible(
              child: SingleChildScrollView(child: list(sheetContext)),
            ),
            const SizedBox(height: HollowSpacing.sm),
          ],
        ),
      ),
    );
    return;
  }
  showHollowDialog(
    context: context,
    builder: (dialogContext) => HollowDialog(
      title: 'Pinned messages',
      width: 420,
      showClose: true,
      content: list(dialogContext),
    ),
  );
}

/// Whether this device may pin and unpin in [serverId]: the same check the
/// message menus use.
bool canPinIn(WidgetRef ref, String serverId) =>
    !serverId.startsWith('conf:') &&
    (ref.watch(myPermissionsProvider(serverId)).whenOrNull(
            data: (perms) => (perms & Permission.manageChannels) != 0) ??
        false);

class _PinnedList extends ConsumerStatefulWidget {
  final String serverId;
  final String channelId;
  final List<String> pinnedIds;
  final String Function(ChannelChatMessage msg) preview;
  final bool touch;
  final ValueChanged<String> onTap;

  const _PinnedList({
    required this.serverId,
    required this.channelId,
    required this.pinnedIds,
    required this.preview,
    required this.touch,
    required this.onTap,
  });

  @override
  ConsumerState<_PinnedList> createState() => _PinnedListState();
}

class _PinnedListState extends ConsumerState<_PinnedList> {
  /// Unpinned from here: gone from the list at once, back if the unpin fails.
  final _unpinned = <String>{};

  /// The node's verdict on the pins this device keeps: the rows that are the pin, and
  /// the pinned ids kept here that are not. Null until read; a failed read shows none
  /// (a row is never shown as a pin on Dart's say).
  PinnedRead? _held;

  @override
  void initState() {
    super.initState();
    ref.read(pinnedReadProvider)(widget.serverId, widget.channelId).then((read) {
      if (mounted) setState(() => _held = read ?? (rows: const <ChannelChatMessage>[], notShown: const <String>{}));
    }).catchError((_) {
      if (mounted) setState(() => _held = (rows: const <ChannelChatMessage>[], notShown: const <String>{}));
    });
    // Past this device's window: the node asks members for the pins it lacks.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) ref.read(channelPeekProvider.notifier).loadPinned(widget.serverId, widget.channelId);
    });
  }

  Future<void> _unpin(String messageId) async {
    final pins = ref.read(pinnedProvider.notifier);
    setState(() => _unpinned.add(messageId));
    pins.applyUnpin(widget.serverId, widget.channelId, messageId);
    try {
      await crdt_api.unpinMessage(
        serverId: widget.serverId,
        channelId: widget.channelId,
        messageId: messageId,
      );
      // The last pin gone: an empty list with its header button already
      // vanished is a dead end, so the list closes.
      final left = widget.pinnedIds.where((id) => !_unpinned.contains(id));
      if (mounted && left.isEmpty) {
        Navigator.of(context).maybePop();
      }
    } catch (e) {
      pins.applyPin(widget.serverId, widget.channelId, messageId);
      if (!mounted) return;
      setState(() => _unpinned.remove(messageId));
      HollowToast.show(
          context,
          friendlyError(e, fallback: "Couldn't unpin that message. Try again."),
          type: HollowToastType.error);
    }
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final touch = widget.touch;
    final canUnpin = canPinIn(ref, widget.serverId);
    final peek = ref.watch(channelPeekProvider.select((m) => m[ChannelPeekNotifier.keyOf(widget.serverId, widget.channelId)]));
    final blocked = ref.watch(blockedUsersProvider);
    final links = ref.watch(deviceLinkProvider);
    final reading = _held == null;
    final held = _held?.rows ?? const <ChannelChatMessage>[];
    final heldIds = {for (final m in held) m.messageId};
    final peeked = [
      for (final m in peek?.pinned.values ?? const <ChannelChatMessage>[])
        if (!heldIds.contains(m.messageId) && widget.pinnedIds.contains(m.messageId) && !blocked.contains(links.identityOf(m.senderId))) m,
    ];
    final loaded = [
      for (final m in [...held.where((m) => !blocked.contains(links.identityOf(m.senderId))), ...peeked])
        if (!_unpinned.contains(m.messageId)) m,
    ]..sort((a, b) => b.timestamp.compareTo(a.timestamp));
    final shownIds = {for (final m in [...held, ...peeked]) m.messageId};
    final notShown = widget.pinnedIds.where((id) => !shownIds.contains(id) && !_unpinned.contains(id)).toSet();
    final status = reading ? PeekStatus.loading : peek?.pinsStatus ?? PeekStatus.idle;
    // Kept here but not the pin (the node said so): not available, never further back.
    final heldOut = (_held?.notShown ?? const <String>{}).intersection(notShown);
    final asked = (peek?.pinsMissing.intersection(notShown) ?? const <String>{}).difference(heldOut);
    final done = status == PeekStatus.done || status == PeekStatus.notKept;
    final nobody = status == PeekStatus.nobody && asked.isNotEmpty;
    final unavailable = (done ? asked.length : 0) + (status == PeekStatus.loading ? 0 : heldOut.length);
    final missing = notShown.length - unavailable - (nobody ? asked.length : 0) - (status == PeekStatus.loading ? heldOut.length : 0);
    final caption = HollowTypography.bodySmall.copyWith(color: hollow.textSecondary);
    final notes = [
      if (nobody) PeekCopy.pinsNobody,
      if (unavailable > 0) PeekCopy.pinsNotAvailable(unavailable),
      if (missing > 0 && status != PeekStatus.loading) pinnedMissingLine(missing),
    ];
    final inset = EdgeInsets.fromLTRB(
      touch ? HollowSpacing.lg : 0,
      loaded.isEmpty ? 0 : HollowSpacing.md,
      touch ? HollowSpacing.lg : 0,
      0,
    );
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        for (var i = 0; i < loaded.length; i++) ...[
          if (i > 0) const HollowDivider(),
          PinnedMessageRow(
            key: ValueKey(loaded[i].messageId),
            serverId: widget.serverId,
            message: loaded[i],
            preview: widget.preview(loaded[i]),
            touch: touch,
            onTap: () => widget.onTap(loaded[i].messageId!),
            onUnpin:
                canUnpin ? () => _unpin(loaded[i].messageId!) : null,
          ),
        ],
        if (loaded.isEmpty && notShown.isEmpty && status != PeekStatus.loading)
          const HollowEmptyState(dense: true, title: 'Nothing is pinned here'),
        if (status == PeekStatus.loading)
          const Padding(
            padding: EdgeInsets.all(HollowSpacing.md),
            child: Center(child: HollowSpinner(delayed: true)),
          ),
        // One caption for every pin not listed, never a stack of lines.
        if (notes.isNotEmpty)
          Padding(
            padding: inset,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Text(notes.join(' '), style: caption),
                if (nobody) ...[
                  const SizedBox(height: HollowSpacing.sm),
                  HollowButton(
                    variant: HollowButtonVariant.ghost,
                    compact: true,
                    onPressed: () => ref.read(channelPeekProvider.notifier).loadPinned(widget.serverId, widget.channelId),
                    child: const Text(PeekCopy.tryAgain),
                  ),
                ],
              ],
            ),
          ),
      ],
    );
  }
}

/// One pinned message: who sent it, when, and what it says, with an image's
/// thumbnail. The whole row jumps to the message. [onUnpin], when given, is a
/// grey Unpin on the row: on hover or keyboard focus on desktop, always there
/// on a phone.
class PinnedMessageRow extends ConsumerStatefulWidget {
  final String serverId;
  final ChannelChatMessage message;
  final String preview;
  final bool touch;
  final VoidCallback onTap;
  final VoidCallback? onUnpin;

  const PinnedMessageRow({
    super.key,
    required this.serverId,
    required this.message,
    required this.preview,
    required this.onTap,
    this.touch = false,
    this.onUnpin,
  });

  @override
  ConsumerState<PinnedMessageRow> createState() => _PinnedMessageRowState();
}

class _PinnedMessageRowState extends ConsumerState<PinnedMessageRow> {
  static const _imageHeight = 80.0;

  bool _hovered = false;
  bool _focused = false;

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final message = widget.message;
    final touch = widget.touch;
    // The person, not a raw device id.
    final master = ref.watch(deviceLinkProvider).identityOf(message.senderId);
    final name = serverDisplayNameFor(
      ref.watch(profileProvider),
      master,
      nickname:
          ref.watch(serverNicknamesProvider(widget.serverId))[master] ?? '',
    );
    final attachment = message.fileAttachment;
    final image = attachment != null && attachment.isImage
        ? attachment.diskPath
        : null;
    // The width follows the picture. One of unknown size may be a sliver.
    final (w, h) = (attachment?.width ?? 0, attachment?.height ?? 0);
    final shortest =
        w > 0 && h > 0 ? math.min(_imageHeight, _imageHeight * w / h) : 0.0;
    final inset = HollowListRow.insetOf(touch: touch);

    final content = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        Row(
          children: [
            Flexible(
              child: NameText(
                name,
                paint: ref.personNamePaint(master, hollow,
                    isSelf: message.isMe),
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: HollowTypography.label,
              ),
            ),
            const SizedBox(width: HollowSpacing.sm),
            Text(
              conversationTimeLabel(message.timestamp),
              style:
                  HollowTypography.caption.copyWith(color: hollow.textTertiary),
            ),
          ],
        ),
        const SizedBox(height: HollowSpacing.xxs),
        if (image != null)
          ClipRRect(
            borderRadius: BorderRadius.circular(
                hollow.pictureRadius(hollow.radiusMd, shortest: shortest)),
            child: gifAwareImage(image, height: _imageHeight),
          )
        else
          Text(
            widget.preview,
            style: (touch ? HollowTypography.bodyTouch : HollowTypography.body)
                .copyWith(
                    color: attachment != null
                        ? hollow.textSecondary
                        : hollow.textPrimary),
            maxLines: 3,
            overflow: TextOverflow.ellipsis,
          ),
      ],
    );

    final onUnpin = widget.onUnpin;
    final Widget? unpin = onUnpin == null
        ? null
        : AnimatedOpacity(
            // Hidden, never removed: it stays in the focus order, and a Tab
            // onto it is what shows it.
            opacity: touch || _hovered || _focused ? 1 : 0,
            duration: HollowDurations.fast,
            alwaysIncludeSemantics: true,
            child: HollowIconButton(
              icon: LucideIcons.pinOff,
              label: 'Unpin',
              size: touch ? 44 : 32,
              onPressed: onUnpin,
            ),
          );

    Widget row = HollowPressable(
      onTap: widget.onTap,
      subtle: true,
      semanticButton: false,
      semanticLabel: 'Pinned message from $name. Show it in the channel',
      borderRadius:
          touch ? BorderRadius.zero : BorderRadius.circular(hollow.radiusMd),
      padding:
          EdgeInsets.symmetric(horizontal: inset, vertical: HollowSpacing.sm),
      child: unpin == null
          ? content
          : Row(
              children: [
                Expanded(child: content),
                const SizedBox(width: HollowSpacing.sm),
                unpin,
              ],
            ),
    );
    // A desktop row sits on the dialog's text edge, its hover past it.
    if (!touch) row = HollowBleed(horizontal: inset, child: row);
    if (unpin == null) return row;
    return Focus(
      canRequestFocus: false,
      skipTraversal: true,
      onFocusChange: (focused) => setState(() => _focused = focused),
      child: MouseRegion(
        onEnter: (_) => setState(() => _hovered = true),
        onExit: (_) => setState(() => _hovered = false),
        child: row,
      ),
    );
  }
}
