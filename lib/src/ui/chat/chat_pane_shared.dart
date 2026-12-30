import 'dart:math' as math;
import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/message_limits.dart';
import 'package:hollow/src/core/message_tokens.dart'
    show assetTokenRegex, emoteTokenRegex;
import 'package:hollow/src/core/models/call_record.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/ui/storage_node/node_offer_card.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/history_statement.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/license_key_provider.dart';
import 'package:hollow/src/core/providers/relay_denial_provider.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/time_labels.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/core/shared_tickers.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/theme/hollow_shadows.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/chat/channel_peek_section.dart';
import 'package:hollow/src/ui/chat/message_row.dart'
    show CallRecordRow, kMessageAvatarSize, kMessageIndent;
import 'package:hollow/src/ui/chat/emote_composer.dart';
import 'package:hollow/src/ui/chat/hollow_link_utils.dart';
import 'package:hollow/src/ui/chat/message_text_parser.dart';
import 'package:hollow/src/ui/chat/staged_hollow_link_card.dart';
import 'package:hollow/src/ui/chat/staged_link_preview_card.dart';
import 'package:hollow/src/ui/components/connection_progress.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_divider.dart';
import 'package:hollow/src/ui/components/peer_id_text.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/hollow_skeleton.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_scroll_behavior.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/components/ui_scale.dart';
import 'package:hollow/src/ui/components/attachment_image.dart';
import 'package:hollow/src/ui/chat/chat_input_shortcuts.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/ui/components/middle_drag_scroll.dart';
import 'package:hollow/src/ui/components/name_text.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

// Shared building blocks for the chat panes: ChatPane (DMs) and
// ChannelChatPane are structural twins, so everything identical between them
// lives here and cannot drift. chat_pane.dart re-exports the public helpers.

/// Bookkeeping for a link preview whose fetch was still in flight when the user
/// hit send (issue #45).
///
/// Sending inside the composer's 600 ms debounce used to leave the landing
/// fetch with nobody listening. [claim] hands the message id back exactly once,
/// and all three compose panes share this so the behaviour cannot drift.
class LatePreviewAttacher {
  ({String url, String messageId})? _pending;

  /// Remembers that [messageId] was sent while [url]'s fetch was in flight.
  /// Only one is tracked, so a newer send supersedes an older pending one.
  void arm(String url, String messageId) {
    _pending = (url: url, messageId: messageId);
  }

  /// Forget any pending attach (pane disposed, preview dismissed).
  void disarm() => _pending = null;

  /// The message id waiting on [url], or null. Consumes the record, so a
  /// duplicate completion cannot attach twice.
  String? claim(String url) {
    final pending = _pending;
    if (pending == null || pending.url != url) return null;
    _pending = null;
    return pending.messageId;
  }

  /// Whether an attach is pending; exposed for tests.
  bool get isArmed => _pending != null;
}

/// The URL a just-sent message still owes a card for, or null if none.
///
/// A send outruns its preview two ways: the debounced fetch is in flight, or it
/// never started because Enter came inside the 600 ms window. The second is
/// what "paste a link and send" looks like, so both have to be covered.
/// Returns null when a card is already staged, when previews are off, and for a
/// Hollow deep link, which renders locally and must never trigger a fetch.
String? pendingPreviewUrl({
  required bool previewsEnabled,
  required bool alreadyStaged,
  required bool stagedLoading,
  required String? stagedUrl,
  required String text,
  required RegExp urlRegex,
}) {
  if (!previewsEnabled || alreadyStaged) return null;
  final url = stagedLoading ? stagedUrl : urlRegex.firstMatch(text)?.group(0);
  if (url == null) return null;
  // `hollow://` never goes near the network, and the scheme check covers link
  // shapes `extractHollowLinks` does not recognise.
  if (url.startsWith('hollow://') || extractHollowLinks(url).isNotEmpty) {
    return null;
  }
  return url;
}

/// Whether two consecutive messages should be grouped (same sender, within 5 min).
bool shouldGroup({
  required bool currentIsMe,
  required bool previousIsMe,
  required DateTime currentTime,
  required DateTime previousTime,
  String? currentSenderId,
  String? previousSenderId,
}) {
  if (currentIsMe != previousIsMe) return false;
  if (currentSenderId != null &&
      previousSenderId != null &&
      currentSenderId != previousSenderId) {
    return false;
  }
  return currentTime.difference(previousTime).inMinutes.abs() < 5;
}

/// Whether a message may tile into its neighbours: a bare sticker run with
/// nothing else attached. A reply header, a reaction bar, an "(edited)" suffix
/// or a file card all need the row's own padding back.
bool stickerTileCandidate({
  required String text,
  required bool hasReply,
  required bool hasReactions,
  required bool hasFile,
  required bool isEdited,
}) =>
    !hasReply &&
    !hasReactions &&
    !hasFile &&
    !isEdited &&
    isStickerOnlyMessage(text);

/// The one-block-asset-per-message rule (issue #36), shared by all three send
/// paths so it cannot drift between them.
///
/// Stickers and GIFs share ONE budget rather than one each, because a per-kind
/// cap would still let a sticker and a GIF stack. The pickers emit one per
/// send, so this covers the hand-typed or pasted `[a:s:…]` / `[a:g:…]`: check
/// the EXPANDED wire text and fail the send visibly, never trim it silently.
bool exceedsAssetLimit(String expandedText) =>
    countBlockAssetTokens(expandedText) > 1;

/// User-facing reason for a refused send, so all three panes say it the same.
const String kAssetLimitMessage = 'One sticker or GIF per message';

/// Only reachable by inserting hundreds of emotes from the picker: typing and
/// pasting already stop at [kMaxMessageBytes].
const String kMessageTooLongMessage = 'This message is too long to send';

/// Why the composer must not send [expandedText] (a text or a caption), or
/// null when it may go. Receivers drop a body over [kMaxMessageBytes] whole.
String? composerSendRefusal(String expandedText) {
  if (exceedsAssetLimit(expandedText)) return kAssetLimitMessage;
  if (utf8ByteLength(expandedText) > kMaxMessageBytes) {
    return kMessageTooLongMessage;
  }
  return null;
}

/// Which seams of a message are continued by its neighbours. A run tiles only
/// where BOTH rows are candidates and already grouped, the same rule that
/// decides whether the avatar repeats.
({bool prev, bool next}) stickerTilingFor({
  required bool selfIsSticker,
  required bool prevIsSticker,
  required bool groupedWithPrev,
  required bool nextIsSticker,
  required bool groupedWithNext,
}) =>
    selfIsSticker
        ? (
            prev: prevIsSticker && groupedWithPrev,
            next: nextIsSticker && groupedWithNext,
          )
        : (prev: false, next: false);

/// Puts a message that failed to send back into [composer], unless a new
/// draft was started while the send ran. [wireText] is the EXPANDED send text,
/// so its emote and asset tokens go back in as placeholders. False when a new
/// draft was kept, so the caller leaves that draft's reply target alone too.
bool restoreFailedDraft(EmoteComposerController composer, String wireText) {
  if (composer.text.isNotEmpty) return false;
  final display = wireText.replaceAllMapped(
      _draftTokenRegex, (m) => composer.displayTextFor(m.group(0)!));
  composer.value = TextEditingValue(
    text: display,
    selection: TextSelection.collapsed(offset: display.length),
  );
  return true;
}

final _draftTokenRegex =
    RegExp('${emoteTokenRegex.pattern}|${assetTokenRegex.pattern}');

/// What every send failure in a chat says when the cause has no sentence of
/// its own.
const String kSendFailedFallback = "Your message didn't send. Try again.";

/// In-conversation search, shared by every chat surface: the newest query
/// wins, and a search that failed never reads as "nothing matched".
class ChatSearchResults<T> {
  List<T> hits = const [];

  /// The query [hits] answer; empty when nothing has been searched.
  String query = '';
  bool failed = false;
  int _querySeq = 0;

  /// Forgets the results, and any search still in flight.
  void clear() {
    _querySeq++;
    hits = const [];
    query = '';
    failed = false;
  }

  /// Runs [search] for [raw]; [update] applies the outcome (a mounted-guarded
  /// setState).
  Future<void> run(
    String raw,
    Future<List<T>> Function(String query) search,
    void Function(VoidCallback apply) update,
  ) async {
    final q = raw.trim();
    final seq = ++_querySeq;
    if (q.isEmpty) {
      update(clear);
      return;
    }
    try {
      final found = await search(q);
      if (seq != _querySeq) return;
      update(() {
        hits = found;
        query = q;
        failed = false;
      });
    } catch (e) {
      if (seq != _querySeq) return;
      debugPrint('[HOLLOW] In-chat search failed: $e');
      update(() {
        hits = const [];
        query = q;
        failed = true;
      });
    }
  }
}

/// Under a chat's search field: the hits, "no match", or a failed search with
/// a retry. Nothing before the first query lands.
class ChatSearchResultsView<T> extends StatelessWidget {
  final ChatSearchResults<T> results;
  final Widget Function(T hit) itemBuilder;
  final VoidCallback onRetry;
  final double maxHeight;

  /// Hits never listed, such as a blocked person's messages.
  final bool Function(T hit)? hidden;

  const ChatSearchResultsView({
    super.key,
    required this.results,
    required this.itemBuilder,
    required this.onRetry,
    this.maxHeight = 200,
    this.hidden,
  });

  @override
  Widget build(BuildContext context) {
    final hidden = this.hidden;
    final hits = hidden == null
        ? results.hits
        : results.hits.where((h) => !hidden(h)).toList();
    if (results.failed) {
      return Padding(
        padding: const EdgeInsets.only(top: HollowSpacing.sm),
        child: HollowEmptyState(
          dense: true,
          title: "Search didn't run",
          action: HollowButton.ghost(
            touch: _isTouchForm,
            onPressed: onRetry,
            child: const Text('Try again'),
          ),
        ),
      );
    }
    if (hits.isEmpty) {
      if (results.query.isEmpty) return const SizedBox.shrink();
      return Padding(
        padding: const EdgeInsets.only(top: HollowSpacing.sm),
        child: HollowEmptyState(
          dense: true,
          title: 'No messages match "${results.query}"',
        ),
      );
    }
    return ConstrainedBox(
      constraints: BoxConstraints(maxHeight: maxHeight),
      child: ListView.builder(
        shrinkWrap: true,
        itemCount: hits.length,
        itemBuilder: (_, index) => itemBuilder(hits[index]),
      ),
    );
  }
}

/// A meeting's chat is never stored, so its search runs over the messages in
/// memory: newest first, at most [limit].
List<storage_api.StoredChannelMessage> searchLoadedChannelMessages(
  List<ChannelChatMessage> messages,
  String query, {
  required String serverId,
  required String channelId,
  int limit = 20,
}) {
  final needle = query.toLowerCase();
  final hits = <storage_api.StoredChannelMessage>[];
  for (var i = messages.length - 1; i >= 0 && hits.length < limit; i--) {
    final m = messages[i];
    if (m.messageId == null || !m.text.toLowerCase().contains(needle)) {
      continue;
    }
    hits.add(storage_api.StoredChannelMessage(
      id: 0,
      serverId: serverId,
      channelId: channelId,
      senderId: m.senderId,
      text: m.text,
      isMine: m.isMe,
      timestamp: m.timestamp.millisecondsSinceEpoch,
      messageId: m.messageId,
    ));
  }
  return hits;
}

/// The header status while OUR link is down ("Offline", or refused by this
/// relay with the reason on hover), else null: read only from
/// [overallConnectionProvider], never from who else is online.
Widget? ownLinkOfflineStatus(WidgetRef ref, {Key? key}) {
  final link = ref.watch(overallConnectionProvider);
  if (link.isOnline) return null;
  if (link == OverallConnection.keyFull) {
    return ConnectionProgress(
        key: key, stage: ConnectionStage.offline, tooltip: kAccessKeyFullText);
  }
  if (link != OverallConnection.refused) {
    return ConnectionProgress(key: key, stage: ConnectionStage.offline);
  }
  final kind = ref.watch(relayLoginDenialProvider);
  return ConnectionProgress(
    key: key,
    stage: ConnectionStage.refused,
    tooltip: kind == null ? null : relayLoginDenialText(kind),
  );
}

/// Whether a date separator should be shown between two timestamps.
bool shouldShowDateSeparator(DateTime current, DateTime? previous) {
  if (previous == null) return true;
  return current.year != previous.year ||
      current.month != previous.month ||
      current.day != previous.day;
}

/// "Today", "Yesterday", "February 16", or "February 16, 2025" for another
/// year, shared by the date separator and the unread line when the two merge.
String chatDayLabel(DateTime date, {DateTime? now}) {
  final today = now ?? DateTime.now();
  final messageDay = DateTime(date.year, date.month, date.day);
  final diff =
      DateTime(today.year, today.month, today.day).difference(messageDay).inDays;
  if (diff == 0) return 'Today';
  if (diff == 1) return 'Yesterday';
  const months = [
    'January', 'February', 'March', 'April', 'May', 'June',
    'July', 'August', 'September', 'October', 'November', 'December',
  ];
  final monthDay = '${months[date.month - 1]} ${date.day}';
  return date.year == today.year ? monthDay : '$monthDay, ${date.year}';
}

/// The day rule between messages: a hairline, the day, a hairline.
///
/// The only thing in a chat that draws all the way across, so an unbalanced
/// gutter shows up at its two ends: with the rail holding [kChatRailWidth] of
/// the right edge, symmetric padding leaves the rule visibly off-centre.
/// [endInset] gives that width back; lists with no rail keep it symmetric.
class DateSeparator extends StatelessWidget {
  final DateTime date;

  /// Padding on the rule's right end. Defaults to matching the left.
  final double endInset;

  const DateSeparator({
    super.key,
    required this.date,
    this.endInset = HollowSpacing.lg,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Padding(
      padding: EdgeInsets.only(
        top: HollowSpacing.lg,
        bottom: HollowSpacing.xs,
        left: HollowSpacing.lg,
        right: endInset,
      ),
      child: Row(
        children: [
          const Expanded(child: HollowDivider()),
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: HollowSpacing.md),
            child: Text(
              chatDayLabel(date),
              style: HollowTypography.caption.copyWith(
                color: hollow.textTertiary,
                fontWeight: FontWeight.w500,
              ),
            ),
          ),
          const Expanded(child: HollowDivider()),
        ],
      ),
    );
  }
}

/// Chronological index of the row the "new messages" line goes above, or null
/// when this visit has no line to draw (issue #54).
///
/// [entrySeenId] is `unreadMarkerProvider`'s pointer to the last message read
/// before this visit: null means no line, the empty string means the
/// conversation was never read. An unrecognised pointer is older than the
/// 200-row window, so everything loaded counts as new.
///
/// Only a MISSED message opens the run: never your own (sending is not
/// arriving) and never one [isLiveAt] says landed while you were looking. A
/// run missed after the last message you saw arrive or sent (the app was in
/// the background) takes the line; otherwise it stays on the first message
/// missed before the visit.
int? unreadDividerIndex({
  required int count,
  required String? entrySeenId,
  required String? Function(int index) messageIdAt,
  required bool Function(int index) isMineAt,
  bool Function(int index)? isLiveAt,
}) {
  if (entrySeenId == null || count == 0) return null;
  var start = 0;
  if (entrySeenId.isNotEmpty) {
    for (var i = count - 1; i >= 0; i--) {
      if (messageIdAt(i) == entrySeenId) {
        start = i + 1;
        break;
      }
    }
  }
  bool seen(int i) => isMineAt(i) || (isLiveAt?.call(i) ?? false);
  var lastSeen = -1;
  for (var i = start; i < count; i++) {
    if (seen(i)) lastSeen = i;
  }
  for (var i = lastSeen + 1; i < count; i++) {
    if (i >= start && !seen(i)) return i;
  }
  for (var i = start; i < count; i++) {
    if (!seen(i)) return i;
  }
  return null;
}

/// The "new messages" line: an accent rule with a New badge at its right end,
/// above the first message that arrived while you were away.
///
/// Accent, like every unread count; red is kept for a mention. A non-null
/// [date] MERGES the day separator into this rule: coming back the next day is
/// the ordinary way to see the line at all, and two full-width rules 30px
/// apart read as a mistake. Deliberately not centred, merged or not, because a
/// centred label reads as another date.
class UnreadDivider extends StatelessWidget {
  /// Matches [DateSeparator.endInset] so the two line up when they do not
  /// merge.
  final double endInset;

  /// The day this row starts when the date separator merges in; null leaves
  /// the line standing alone.
  final DateTime? date;

  const UnreadDivider({super.key, this.endInset = HollowSpacing.lg, this.date});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final line = Container(height: 1, color: hollow.accent);
    final day = date == null ? null : chatDayLabel(date!);
    return Padding(
      padding: EdgeInsets.only(
        // Merged, this rule is also the day separator, so it takes that
        // separator's breathing room above.
        top: day == null ? HollowSpacing.sm : HollowSpacing.lg,
        bottom: HollowSpacing.xxs,
        left: HollowSpacing.lg,
        right: endInset,
      ),
      child: Semantics(
        header: true,
        label: day == null ? 'New messages' : 'New messages, $day',
        child: ExcludeSemantics(
          child: Row(
            children: [
              Expanded(child: line),
              if (day != null) ...[
                Padding(
                  padding:
                      const EdgeInsets.symmetric(horizontal: HollowSpacing.md),
                  child: Text(
                    day,
                    style: HollowTypography.caption.copyWith(
                      color: hollow.accentText,
                      fontWeight: FontWeight.w500,
                    ),
                  ),
                ),
                Expanded(child: line),
              ],
              const SizedBox(width: HollowSpacing.sm),
              const HollowBadge('New', kind: HollowBadgeKind.accent),
            ],
          ),
        ),
      ),
    );
  }
}

/// A gif-or-static thumbnail for a file on disk.
Widget gifAwareImage(String path, {double? width, double? height}) =>
    AttachmentImage(
      path: path,
      animated: path.toLowerCase().endsWith('.gif'),
      width: width,
      height: height,
      fit: BoxFit.cover,
    );

/// Whether a [SelectionArea] wrapped AROUND a scrolling message list would
/// misbehave, so it must be scoped to the ROWS instead (issue #35).
///
/// Upstream, not ours: Flutter's scrollable selection delegate adds the scroll
/// delta in LOCAL space and subtracts it in GLOBAL space, and the root
/// `UiScale` transform between the two leaves an error of
/// `scrollOffset * (scale - 1)`. The phantom edge lands in the auto-scroll zone
/// and `EdgeDraggingAutoScroller` never stops on pointer-up. Scoping to the row
/// removes the Scrollable from between the region and the selectables, at the
/// cost of cross-message drag-selection, so it is spent only at scales where
/// the bug is real. Delete once upstream fixes the transform math; guarded by
/// test/widget/chat_selection_autoscroll_test.dart.
bool selectionMustBeScopedToRows(BuildContext context) {
  final scale = UiScaleInfo.maybeOf(context)?.effective ?? 1.0;
  return (scale - 1.0).abs() >= 0.001;
}

/// The chat surfaces' [SelectionArea], with no context menu because message
/// actions own that. Per-row inside a list builder [key] MUST forward the
/// wrapped row's key: the wrapper is the widget the sliver sees, and
/// `findChildIndexCallback` reads that key.
Widget chatSelectionArea({Key? key, required Widget child}) => SelectionArea(
      key: key,
      contextMenuBuilder: (_, _) => const SizedBox.shrink(),
      child: child,
    );

/// The reversed chat list shell, where the iron rules live for BOTH panes (see
/// feedback_reverse_chat_lists): `reverse: true` with the newest message at
/// builder index 0 pinned to the bottom, and [findChildIndexCallback] so keyed
/// rows MOVE across index slots instead of remounting when a new message shifts
/// every revIndex by one (guarded by
/// test/widget/chat_list_element_reuse_test.dart).
///
/// [indexByMessageId] holds every row's own id first, then the folded album
/// items as aliases of their anchor's index; only a row's own id moves a row.
///
/// Also the one chokepoint for the chat text size preference (issue #20): the
/// list is wrapped in [ChatTextScale], so DM, channel and mobile surfaces scale
/// together.
Widget reversedChatList({
  required BuildContext context,
  Key? listKey,
  required ItemScrollController itemScrollController,
  required ItemPositionsListener itemPositionsListener,
  ScrollOffsetController? scrollOffsetController,
  required int itemCount,
  required Map<String, int> indexByMessageId,
  required Widget Function(BuildContext context, int revIndex) itemBuilder,
  // Mobile passes false: the touch long-press would fight the action sheet's
  // gesture on every bubble.
  bool selectionArea = true,
  EdgeInsets padding = const EdgeInsets.symmetric(vertical: HollowSpacing.sm),
  // The scrollbar and jump controls (issue #54), off for surfaces that are not
  // a live feed.
  bool scrollRail = true,
  VoidCallback? onJumpToNewest,
  // REVERSED index of the row the "new messages" line sits above (issue #54).
  int? unreadRevIndex,
}) {
  // Issue #35: scoped to the rows when scaled.
  final perRowSelection = selectionArea && selectionMustBeScopedToRows(context);
  // Desktop only, and a real column beside the list rather than an overlay on
  // top of it; see [chatListWithRail].
  final showRail = scrollRail && !_isTouchForm;
  final rowIds = _rowIdsByIndex(indexByMessageId);

  final list = ScrollConfiguration(
    behavior: ScrollConfiguration.of(context).copyWith(scrollbars: false),
    child: ScrollablePositionedList.builder(
      key: listKey,
      itemScrollController: itemScrollController,
      itemPositionsListener: itemPositionsListener,
      scrollOffsetController: scrollOffsetController,
      reverse: true,
      initialScrollIndex: 0,
      initialAlignment: 0.0,
      padding: padding,
      itemCount: itemCount,
      findChildIndexCallback: (key) {
        if (key is! ValueKey<Object>) return null;
        final id = key.value;
        if (id is! String) return null;
        final i = indexByMessageId[id];
        // A folded album item is no row of its own: two live rows naming one
        // index leave one of them stuck in the sliver, and the list goes dead.
        if (i == null || rowIds[i] != id) return null;
        return itemCount - 1 - i;
      },
      itemBuilder: perRowSelection
          ? (context, revIndex) {
              final row = itemBuilder(context, revIndex);
              // Forward the row's ValueKey: findChildIndexCallback above reads
              // that key to move rows instead of remounting them.
              return chatSelectionArea(key: row.key, child: row);
            }
          : itemBuilder,
    ),
  );
  final selectable =
      (!selectionArea || perRowSelection) ? list : chatSelectionArea(child: list);
  // Reversed list: older messages lie toward the top, where offsets grow.
  final scroller = scrollOffsetController;
  final scrollable = _isTouchForm || scroller == null
      ? selectable
      : MiddleDragScroll(
          onScrollBy: (down) {
            scroller.jumpScroll(-down);
            return true;
          },
          child: selectable,
        );
  if (!showRail) return ChatTextScale(child: scrollable);
  return ChatTextScale(
    child: chatListWithRail(
      list: scrollable,
      rail: ChatScrollRail(
        itemCount: itemCount,
        controller: itemScrollController,
        positions: itemPositionsListener,
        onJumpToNewest: onJumpToNewest,
        unreadRevIndex: unreadRevIndex,
        rowKeyAt: (revIndex) => rowIds[itemCount - 1 - revIndex] ?? revIndex,
        scrollOffsetController: scrollOffsetController,
      ),
    ),
  );
}

/// The id each row is keyed by, per chronological index. The first id of an
/// index is the row's own; album items alias their anchor after it.
Map<int, String> _rowIdsByIndex(Map<String, int> indexByMessageId) {
  final ids = <int, String>{};
  for (final e in indexByMessageId.entries) {
    ids.putIfAbsent(e.value, () => e.key);
  }
  return ids;
}

/// Puts the scrollbar [rail] in a column of its own to the right of [list].
///
/// NOT a Stack overlay: `Stack([list, Positioned.fill(rail)])` paints correctly
/// and then never receives a pointer, because every pointer over the rail goes
/// to the scrollable underneath. A column cannot have that argument, and a
/// reserved gutter is what the rest of the app does (`HollowScrollBehavior`).
Widget chatListWithRail({required Widget list, required Widget rail}) {
  return Row(
    // `stretch` needs a bounded box, which the pane's Expanded provides
    // (feedback_dart_patterns).
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      Expanded(child: list),
      SizedBox(width: kChatRailWidth, child: rail),
    ],
  );
}

/// Width of the chat's scrollbar column: the [kScrollGutter] every other
/// scrollable reserves, plus the unusable [kWindowEdgeDeadStrip].
///
/// The list ends where this begins, which buys the one strip of the pane the
/// message hover action bar cannot reach: that bar is an OverlayEntry centred
/// on whatever row the pointer is over, so anything floating INSIDE the list
/// ends up under it (issue #54).
const double kChatRailWidth = kWindowEdgeDeadStrip + kScrollGutter;

/// Dead strip along the window's outer edge, kept clear of anything clickable.
///
/// The frameless window's resize border lives INSIDE the client area, and
/// `window_manager` answers WM_NCHITTEST there, so those pixels never become a
/// Flutter pointer event: a control hugging the edge renders perfectly, passes
/// every widget test and does nothing when clicked.
const double kWindowEdgeDeadStrip = 8.0;

/// Height of a jump cap: the cap already fills the rail's live width, so height
/// is the only dimension left to make it a comfortable target.
const double _kCapExtent = 22.0;

/// Gap between a cap and the track. Load bearing, not decoration: it is what
/// proves the painted track stops where the thumb's travel stops, instead of
/// showing scroll room that does not exist.
const double kRailSegmentGap = HollowSpacing.xs;

/// Resting fill shared by all three segments of the rail: roughly a third of
/// the thumb's contrast, so cap and track read as one control without running a
/// grey stripe down the chat. Below this it vanishes at 1x.
Color railSegmentFill(HollowTheme hollow, {required bool active}) =>
    hollow.textSecondary.withValues(alpha: active ? 0.18 : 0.10);

/// Right-end padding for a full-width chat rule on a list that carries the
/// rail: [kChatRailWidth] already sits between the list and the pane edge, so
/// the rule needs only a hair more to keep off the groove.
const double kChatRuleEndInset = HollowSpacing.xxs;

/// Height of the unread mark on the track. Any taller and it reads as a second,
/// stubbier thumb rather than as a line.
const double kRailUnreadMarkHeight = 3.0;

/// How far from the unread mark a tap still counts as aiming at it.
const double kRailUnreadSnap = 8.0;

/// Clearance between the rail and the chrome above and below it. Without it the
/// caps sit flush against the header's and composer's borders, which reads as
/// two controls jammed into the corners of the message area.
const double kRailEndInset = HollowSpacing.sm;

/// True where a drag rail would fight the platform's own edge gestures.
bool get _isTouchForm => Platform.isAndroid || Platform.isIOS;

/// The chat feed's scrollbar and jump controls (issue #54).
///
/// [ScrollablePositionedList] has no pixel offset a [Scrollbar] could map onto,
/// so the rail keeps its own: the height of every row it has seen laid out,
/// and the average of those for rows it has not. Sizing the thumb by the COUNT
/// of visible rows instead made it grow and shrink with whatever was on screen,
/// and a drag then fed that size back into where the pointer pointed, so the
/// list flicked between two places under a still pointer (#158, worst in a
/// voice room's narrow chat, where one card is many lines tall). Indexes are
/// the REVERSED builder indexes (feedback_reverse_chat_lists), so a HIGHER
/// index is further UP.
///
/// The jump controls are CAPS at the ends of the track, where a native
/// scrollbar puts its arrows, rather than buttons floating inside the list,
/// which the message hover bar covers. Desktop only: on touch a drag rail would
/// sit under the platform's edge-swipe gesture.
class ChatScrollRail extends StatefulWidget {
  final int itemCount;
  final ItemScrollController controller;
  final ItemPositionsListener positions;

  /// Releases the "frozen while reading" display cap and snaps to the newest
  /// message. The pane owns that state, and jumping to index 0 of a frozen list
  /// lands on the wrong message.
  final VoidCallback? onJumpToNewest;

  /// REVERSED index of the row under the "new messages" line, or null when this
  /// visit has no line. A tap near the mark snaps onto it.
  final int? unreadRevIndex;

  /// A key that stays with a row while new messages shift every index (its
  /// message id), so a measured height stays with its row. Null = the index.
  final Object Function(int revIndex)? rowKeyAt;

  /// Lets a thumb drag move the list by pixels, as a native scrollbar does.
  /// Without it a drag jumps to the place under the pointer instead.
  final ScrollOffsetController? scrollOffsetController;

  const ChatScrollRail({
    super.key,
    required this.itemCount,
    required this.controller,
    required this.positions,
    this.onJumpToNewest,
    this.unreadRevIndex,
    this.rowKeyAt,
    this.scrollOffsetController,
  });

  @override
  State<ChatScrollRail> createState() => _ChatScrollRailState();
}

class _ChatScrollRailState extends State<ChatScrollRail> {
  bool _hovering = false;
  bool _dragging = false;

  /// The thumb's height when the drag began, held for the whole drag: rows
  /// measured on the way change the estimate, and a thumb resizing under the
  /// pointer moves the place the pointer maps to.
  double? _dragThumb;

  /// Height in pixels of every row seen laid out, by [ChatScrollRail.rowKeyAt].
  final Map<Object, double> _heights = {};

  /// The list's viewport height, which is the rail's own (they share a row).
  double _viewport = 0;

  /// Latest model, for the jumps a gesture makes between two builds.
  _RailMetrics? _metrics;

  /// The model a drag maps the pointer through, fixed at its start, so the
  /// list moves by the same pixels per pointer pixel while rows get measured.
  _RailMetrics? _dragMetrics;

  /// A jump into a row whose height was a guess, placed again once the list
  /// has laid that row out.
  ({Object key, int revIndex, double into, double height})? _settle;

  /// Leading edge in pixels of each row laid out at the last position update,
  /// by [ChatScrollRail.rowKeyAt]: rows in both updates show which way the
  /// list moved.
  Map<Object, double> _lastLeads = const {};

  /// Which way every row on screen moved at the update [_motionFor] (-1 =
  /// toward the oldest, 1 = toward the newest, 0 = not all one way).
  int _motion = 0;
  Iterable<ItemPosition>? _motionFor;

  /// Where the thumb was last drawn, for holding it to [_motion].
  double? _lastTop;

  @override
  void initState() {
    super.initState();
    widget.positions.itemPositions.addListener(_onPositions);
  }

  @override
  void didUpdateWidget(ChatScrollRail old) {
    super.didUpdateWidget(old);
    if (old.positions != widget.positions) {
      old.positions.itemPositions.removeListener(_onPositions);
      widget.positions.itemPositions.addListener(_onPositions);
    }
  }

  @override
  void dispose() {
    widget.positions.itemPositions.removeListener(_onPositions);
    super.dispose();
  }

  void _onPositions() {
    final positions = widget.positions.itemPositions.value;
    _measure(positions);
    _noteMotion(positions);
    final settle = _settle;
    if (settle == null) return;
    _settle = null;
    if (settle.revIndex >= widget.itemCount ||
        _keyAt(settle.revIndex) != settle.key) {
      return;
    }
    final measured = _heights[settle.key];
    if (measured == null || (measured - settle.height).abs() < 1.0) return;
    _jumpIntoRow(settle.revIndex, settle.into.clamp(0.0, measured), measured,
        settle: false);
  }

  Object _keyAt(int revIndex) => widget.rowKeyAt?.call(revIndex) ?? revIndex;

  /// Notes which way the list moved since the last update, from the rows laid
  /// out in both; a jump shares no row and counts as no motion.
  void _noteMotion(Iterable<ItemPosition> positions) {
    final leads = <Object, double>{};
    var lo = double.infinity;
    var hi = double.negativeInfinity;
    var shared = 0;
    for (final p in positions) {
      if (p.index < 0 || p.index >= widget.itemCount) continue;
      final key = _keyAt(p.index);
      final lead = p.itemLeadingEdge * _viewport;
      leads[key] = lead;
      final before = _lastLeads[key];
      if (before == null) continue;
      shared++;
      final moved = lead - before;
      if (moved < lo) lo = moved;
      if (moved > hi) hi = moved;
    }
    _lastLeads = leads;
    // Reversed list: rows sliding toward the bottom edge = toward the oldest.
    _motion = shared == 0 ? 0 : (hi < -0.5 ? -1 : (lo > 0.5 ? 1 : 0));
    _motionFor = positions;
  }

  /// Records the rows the list has laid out (unclipped, the cache extent too).
  void _measure(Iterable<ItemPosition> positions) {
    if (_viewport <= 0) return;
    for (final p in positions) {
      if (p.index < 0 || p.index >= widget.itemCount) continue;
      final h = (p.itemTrailingEdge - p.itemLeadingEdge) * _viewport;
      if (h > 0) _heights[_keyAt(p.index)] = h;
    }
    // Rows paged out or deleted leave their heights behind; keep it bounded.
    if (_heights.length > widget.itemCount * 2 + 256) {
      final live = {for (var i = 0; i < widget.itemCount; i++) _keyAt(i)};
      _heights.removeWhere((k, _) => !live.contains(k));
    }
  }

  /// Jumps so the point [fraction] of the way down the scrollable height (0 =
  /// the oldest message at the top) is the top of the viewport.
  void _jumpToFraction(double fraction) {
    final m = _metrics;
    if (!widget.controller.isAttached ||
        widget.itemCount == 0 ||
        m == null ||
        m.heights.length != widget.itemCount) {
      return;
    }
    final f = fraction.clamp(0.0, 1.0);
    if (f >= 1.0) {
      widget.controller.jumpTo(index: 0, alignment: 0.0);
      return;
    }
    final target = f * m.scrollable;
    var above = 0.0;
    for (var i = widget.itemCount - 1; i >= 0; i--) {
      final h = m.heights[i];
      if (above + h > target || i == 0) {
        _jumpIntoRow(i, target - above, h);
        return;
      }
      above += h;
    }
  }

  /// Puts the viewport's top edge [into] pixels below the top of row
  /// [revIndex], taking the row as [height] tall. A row never measured is
  /// placed again once it has been, or a wrong guess at the oldest row leaves
  /// blank space above it.
  void _jumpIntoRow(int revIndex, double into, double height,
      {bool settle = true}) {
    if (!widget.controller.isAttached || _viewport <= 0) return;
    // Alignment places the row's BOTTOM edge, measured up from the bottom.
    final alignment = 1.0 + (into - height) / _viewport;
    _settle = settle
        ? (key: _keyAt(revIndex), revIndex: revIndex, into: into, height: height)
        : null;
    widget.controller
        .jumpTo(index: revIndex, alignment: alignment.clamp(0.0, 1.0));
  }

  /// The oldest message with its top at the top of the list. Jumping to its
  /// index alone puts its BOTTOM at the bottom, with blank space above it.
  void _jumpToOldest() => _jumpToFraction(0);

  /// Lands the unread line in the upper-middle of the viewport, like the
  /// reply-jump, so the first new message reads downward from there.
  void _jumpToUnread() {
    final index = widget.unreadRevIndex;
    if (index == null || !widget.controller.isAttached) return;
    widget.controller.jumpTo(
      index: index.clamp(0, widget.itemCount - 1),
      alignment: 0.6,
    );
  }

  /// Where the unread mark sits on a track of [trackHeight], or null when there
  /// is nothing to mark.
  ///
  /// The mark is a LOCATOR, so it maps onto the WHOLE track rather than onto
  /// the thumb's travel, which in a barely-overflowing list squeezes every
  /// position into the remainder. Jumping stays exact either way.
  double? _unreadCentre(double trackHeight, _RailMetrics metrics) {
    final index = widget.unreadRevIndex;
    if (index == null || widget.itemCount <= 1) return null;
    final fraction = metrics.fractionAbove(index.clamp(0, widget.itemCount - 1));
    // Keep the whole target on the track; at either extreme half of it would
    // hang off the end.
    final limit = trackHeight - kRailUnreadSnap;
    if (limit <= kRailUnreadSnap) return trackHeight / 2;
    return (fraction * trackHeight).clamp(kRailUnreadSnap, limit);
  }

  void _jumpToNewest() {
    final release = widget.onJumpToNewest;
    if (release != null) {
      release();
      return;
    }
    if (widget.controller.isAttached) {
      widget.controller.jumpTo(index: 0, alignment: 0.0);
    }
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return LayoutBuilder(builder: (context, constraints) {
      _viewport = constraints.maxHeight;
      return ValueListenableBuilder<Iterable<ItemPosition>>(
        valueListenable: widget.positions.itemPositions,
        builder: (context, positions, _) {
          _measure(positions);
          final metrics = _metrics = _RailMetrics.from(
              positions, widget.itemCount, _viewport,
              (i) => _heights[_keyAt(i)]);
          if (metrics == null) return const SizedBox.shrink();
          return _rail(hollow, metrics,
              identical(positions, _motionFor) ? _motion : 0);
        },
      );
    });
  }

  /// Cap, track, cap: three segments of one width in one column.
  ///
  /// The caps are ALWAYS drawn, dimmed and inert at the end they point to,
  /// because showing and hiding them resizes the track and shifts the thumb.
  /// Inert means no `onTap` and no semantic label, so nothing announces a dead
  /// button.
  Widget _rail(HollowTheme hollow, _RailMetrics metrics, int motion) {
    return Padding(
      // Everything interactive stays [kWindowEdgeDeadStrip] clear of the
      // window's outer edge.
      padding: const EdgeInsets.only(
        right: kWindowEdgeDeadStrip,
        top: kRailEndInset,
        bottom: kRailEndInset,
      ),
      child: MouseRegion(
        onEnter: (_) => setState(() => _hovering = true),
        onExit: (_) => setState(() => _hovering = false),
        child: Column(
          children: [
            _RailCap(
              hollow: hollow,
              icon: LucideIcons.chevronsUp,
              label: 'Jump to the oldest message',
              tooltip: 'Jump to top',
              onTap: _jumpToOldest,
              enabled: !metrics.atOldest,
            ),
            const SizedBox(height: kRailSegmentGap),
            Expanded(child: _track(hollow, metrics, motion)),
            const SizedBox(height: kRailSegmentGap),
            _RailCap(
              hollow: hollow,
              icon: LucideIcons.chevronsDown,
              label: 'Jump to the newest message',
              tooltip: 'Jump to present',
              onTap: _jumpToNewest,
              enabled: !metrics.atNewest,
            ),
          ],
        ),
      ),
    );
  }

  Widget _track(HollowTheme hollow, _RailMetrics metrics, int motion) {
    final active = _hovering || _dragging;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: railSegmentFill(hollow, active: active),
        borderRadius: BorderRadius.circular(kScrollGutter / 2),
      ),
      child: LayoutBuilder(
        builder: (context, constraints) {
          final trackHeight = constraints.maxHeight;
          final thumbHeight = (_dragThumb ??
                  (metrics.extent * trackHeight).clamp(28.0, trackHeight))
              .clamp(0.0, trackHeight);
          // The thumb's top is scaled into `trackHeight - thumbHeight`, its
          // real travel, or the oldest page could never be reached.
          final travel = trackHeight - thumbHeight;
          var top = metrics.offset * travel;
          // Each row measured for the first time moves the average standing
          // in for unseen rows, and with it the thumb's size and place: while
          // the list moves one way, the thumb follows it or stays, never
          // stepping back against a steady wheel.
          final last = _lastTop;
          if (last != null && motion < 0) top = math.min(top, last);
          if (last != null && motion > 0) top = math.max(top, last);
          top = top.clamp(0.0, math.max(0.0, travel));
          _lastTop = top;
          final unreadCentre = _unreadCentre(trackHeight, metrics);
          bool onThumb(double dy) => dy >= top && dy <= top + thumbHeight;
          return GestureDetector(
            behavior: HitTestBehavior.opaque,
            // A press on the thumb is a grab, as on a native scrollbar: only
            // the bare track jumps. A press that rests before it moves reaches
            // here too, 100 ms in.
            onTapDown: (d) {
              final dy = d.localPosition.dy;
              if (onThumb(dy)) return;
              _jumpFromPointer(dy, trackHeight, thumbHeight);
            },
            onVerticalDragStart: (d) {
              setState(() {
                _dragging = true;
                _dragThumb = thumbHeight;
                _dragMetrics = metrics;
              });
              // A grab on the thumb keeps the list where it is; a grab beside
              // it brings the thumb to the pointer first, as a press does.
              final dy = d.localPosition.dy;
              if (!onThumb(dy) || widget.scrollOffsetController == null) {
                _jumpFromPointer(dy, trackHeight, thumbHeight);
              }
            },
            onVerticalDragUpdate: (d) =>
                _dragBy(d, trackHeight, thumbHeight),
            onVerticalDragEnd: (_) => _endDrag(),
            onVerticalDragCancel: _endDrag,
            child: Semantics(
              label: 'Message list scrollbar',
              child: Stack(
                children: [
                  Positioned(
                    top: top,
                    height: thumbHeight,
                    // Centred in its track, which is flush against the live
                    // edge of the gutter, so the thumb lands where every other
                    // scrollbar in the app draws one.
                    left: (constraints.maxWidth - 6) / 2,
                    width: 6,
                    child: AnimatedContainer(
                      duration: HollowDurations.fast,
                      decoration: BoxDecoration(
                        color: hollow.textSecondary
                            .withValues(alpha: active ? 0.55 : 0.28),
                        borderRadius: BorderRadius.circular(HollowRadius.pill),
                      ),
                    ),
                  ),
                  // A real control, not paint, so it can be hit, hovered and
                  // reached by a screen reader. Above the thumb, which would
                  // otherwise take the click where the two overlap. A drag
                  // starting here still drags: the track's recognizer beats a
                  // child's tap once the pointer moves.
                  if (unreadCentre != null)
                    Positioned(
                      top: unreadCentre - kRailUnreadSnap,
                      height: kRailUnreadSnap * 2,
                      left: 0,
                      right: 0,
                      child: HollowTooltip(
                        message: 'Jump to new messages',
                        child: HollowPressable(
                          semanticLabel: 'Jump to the first unread message',
                          onTap: _jumpToUnread,
                          child: Center(
                            child: Container(
                              height: kRailUnreadMarkHeight,
                              decoration: BoxDecoration(
                                color: hollow.error,
                                borderRadius: BorderRadius.circular(
                                    kRailUnreadMarkHeight / 2),
                              ),
                            ),
                          ),
                        ),
                      ),
                    ),
                ],
              ),
            ),
          );
        },
      ),
    );
  }

  /// Moves the list by the pixels the pointer moved, scaled once for the whole
  /// drag: a thumb pulled up shows older messages, and only ever older ones.
  void _dragBy(DragUpdateDetails d, double trackHeight, double thumbHeight) {
    final scroller = widget.scrollOffsetController;
    final m = _dragMetrics;
    final travel = trackHeight - thumbHeight;
    if (scroller == null || m == null || travel <= 0) {
      _jumpFromPointer(d.localPosition.dy, trackHeight, thumbHeight);
      return;
    }
    // Reversed list: pixels grow toward the OLDEST end, the top of the track.
    final pixels = -d.delta.dy * m.scrollable / travel;
    final now = _metrics;
    // A pixel scroll lays out every row it passes; past two screens a flick
    // over a long history would build thousands in one frame, so it lands by
    // index instead, where those pixels end.
    if (pixels.abs() > 2 * _viewport && now != null) {
      _jumpToFraction((now.offset * now.scrollable - pixels) / now.scrollable);
      return;
    }
    scroller.jumpScroll(pixels);
  }

  void _endDrag() => setState(() {
        _dragging = false;
        _dragThumb = null;
        _dragMetrics = null;
      });

  /// Maps a pointer on the track to a position, treating the pointer as the
  /// MIDDLE of the thumb so the list does not jump out from under the grab.
  ///
  /// The top of the track is the OLDEST end, the direction
  /// [_RailMetrics.offset] measures, so the normalised pointer IS the fraction
  /// and inverting it sends every drag the wrong way
  /// (test/widget/chat_scroll_rail_test.dart).
  void _jumpFromPointer(double dy, double trackHeight, double thumbHeight) {
    final travel = trackHeight - thumbHeight;
    final metrics = _metrics;
    if (travel <= 0 || metrics == null) return;
    // The mark is 3px of a 10px gutter, too small to hit exactly, so anything
    // within [kRailUnreadSnap] snaps to the message rather than to the
    // pointer's fraction.
    final centre = _unreadCentre(trackHeight, metrics);
    if (centre != null && (dy - centre).abs() <= kRailUnreadSnap) {
      _jumpToUnread();
      return;
    }
    _jumpToFraction(((dy - thumbHeight / 2) / travel).clamp(0.0, 1.0));
  }

}

/// One end cap of the rail: a chevron on a pill the width of the gutter,
/// matching the track's fill so the two read as one segmented control.
///
/// [enabled] false is the "you are already there" state: the pill stays (that
/// is what holds the track's length still) and it stops being a button, with no
/// `onTap`, tooltip or semantic label, so nothing offers a dead action.
class _RailCap extends StatelessWidget {
  final HollowTheme hollow;
  final IconData icon;
  final String label;
  final String tooltip;
  final VoidCallback onTap;
  final bool enabled;

  const _RailCap({
    required this.hollow,
    required this.icon,
    required this.label,
    required this.tooltip,
    required this.onTap,
    required this.enabled,
  });

  @override
  Widget build(BuildContext context) {
    final radius = BorderRadius.circular(kScrollGutter / 2);
    final pill = SizedBox(
      height: _kCapExtent,
      width: double.infinity,
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: railSegmentFill(hollow, active: false),
          borderRadius: radius,
        ),
        child: HollowPressable(
          semanticLabel: enabled ? label : null,
          onTap: enabled ? onTap : null,
          disabled: !enabled,
          // `backgroundColor: null` rests at the hover colour with ZERO ALPHA
          // rather than `Colors.transparent`, so the lift never lerps through
          // black (feedback_hover_state_patterns).
          borderRadius: radius,
          padding: EdgeInsets.zero,
          child: Center(
            // EXACTLY the pill's width: an icon box wider than the pill is
            // clamped to it and the glyph ends up off-centre. Widget tests
            // cannot catch that, because the test font draws every glyph as a
            // filled box.
            child: Icon(icon, size: kScrollGutter, color: hollow.textSecondary),
          ),
        ),
      ),
    );
    return enabled ? HollowTooltip(message: tooltip, child: pill) : pill;
  }
}

/// Where the thumb sits and how big it is, in pixels: rows laid out now are
/// exact, rows never seen count as the average of those measured. Null when
/// the whole conversation fits.
class _RailMetrics {
  /// 0 = thumb at the top of its travel (oldest), 1 = at the bottom (newest).
  final double offset;

  /// Visible share of the conversation, 0..1.
  final double extent;
  final bool atNewest;
  final bool atOldest;

  /// Pixels the list can scroll: everything above and below the viewport.
  final double scrollable;

  /// Every row's height, measured or estimated, by reversed index.
  final List<double> heights;

  /// Sum of [heights].
  final double total;

  const _RailMetrics({
    required this.offset,
    required this.extent,
    required this.atNewest,
    required this.atOldest,
    required this.scrollable,
    required this.heights,
    required this.total,
  });

  /// Share of the conversation above the top of row [revIndex], 0..1.
  double fractionAbove(int revIndex) {
    if (total <= 0) return 0;
    var above = 0.0;
    for (var i = heights.length - 1; i > revIndex; i--) {
      above += heights[i];
    }
    return (above / total).clamp(0.0, 1.0);
  }

  static _RailMetrics? from(Iterable<ItemPosition> positions, int itemCount,
      double viewport, double? Function(int revIndex) measured) {
    if (itemCount <= 1 || positions.isEmpty || viewport <= 0) return null;
    final laidOut = <int, ItemPosition>{};
    var minIndex = itemCount;
    var maxIndex = -1;
    for (final p in positions) {
      if (p.index < 0 || p.index >= itemCount) continue;
      laidOut[p.index] = p;
      if (p.index < minIndex) minIndex = p.index;
      if (p.index > maxIndex) maxIndex = p.index;
    }
    if (maxIndex < 0) return null;
    final known = List<double?>.generate(itemCount, measured);
    var sum = 0.0;
    var count = 0;
    for (final h in known) {
      if (h != null) {
        sum += h;
        count++;
      }
    }
    final average = count == 0 ? viewport / laidOut.length : sum / count;
    final heights = [for (final h in known) h ?? average];
    final total = heights.fold(0.0, (a, b) => a + b);

    // Edges are in viewport heights measured UP from the bottom (reversed).
    var above = 0.0;
    var below = 0.0;
    for (final p in laidOut.values) {
      final lead = p.itemLeadingEdge * viewport;
      final trail = p.itemTrailingEdge * viewport;
      above += math.max(0.0, trail - math.max(lead, viewport));
      below += math.max(0.0, math.min(trail, 0.0) - lead);
    }
    for (var i = 0; i < itemCount; i++) {
      if (laidOut.containsKey(i)) continue;
      if (i > maxIndex) {
        above += heights[i];
      } else if (i < minIndex) {
        below += heights[i];
      }
    }
    // Under a pixel either way is the end: the list rounds its edges.
    final scrollable = above + below;
    if (scrollable < 1.0) return null;
    return _RailMetrics(
      offset: (above / scrollable).clamp(0.0, 1.0),
      extent: (viewport / (scrollable + viewport)).clamp(0.0, 1.0),
      atNewest: below < 1.0,
      atOldest: above < 1.0,
      scrollable: scrollable,
      heights: heights,
      total: total,
    );
  }
}

/// One keyed chat-row shell: optional date separator above, extra top padding
/// on group headers. Keyed by message id because rows hold per-item state
/// (spoiler reveal, hover, decoded frames) that must not shift onto another
/// message on a delete or trim.
Widget dateSeparatedChatRow({
  required Object rowKey,
  required DateTime timestamp,
  required DateTime? prevTimestamp,
  required bool showHeader,
  required Widget child,
  // True where [reversedChatList] hangs a rail, so the date rule can give that
  // width back out of its right end and stay level.
  bool railGutter = false,
  // The first row that arrived while the reader was away, so the "new
  // messages" line goes above it (issue #54).
  bool unreadDivider = false,
  // DM calls and Hollow notes placed by time: those since the previous row sit
  // above this one, those after the newest row below it (see
  // [callRecordsAround]).
  List<DmTimelineMark> callsBefore = const [],
  List<DmTimelineMark> callsAfter = const [],
}) {
  final endInset =
      railGutter && !_isTouchForm ? kChatRuleEndInset : HollowSpacing.lg;
  final lines = <Widget>[];
  var last = prevTimestamp;
  void addCalls(List<DmTimelineMark> marks) {
    for (final mark in marks) {
      if (shouldShowDateSeparator(mark.placedAt, last)) {
        lines.add(DateSeparator(date: mark.placedAt, endInset: endInset));
      }
      lines.add(dmTimelineMarkRow(mark));
      last = mark.placedAt;
    }
  }

  addCalls(callsBefore);
  final showDate = shouldShowDateSeparator(timestamp, last);
  final messageWidget = showHeader
      ? Padding(
          padding: const EdgeInsets.only(top: HollowSpacing.sm),
          child: child,
        )
      : child;
  // A row carrying BOTH becomes one rule, not two (see [UnreadDivider.date]).
  if (showDate && !unreadDivider) {
    lines.add(DateSeparator(date: timestamp, endInset: endInset));
  }
  if (unreadDivider) {
    lines.add(UnreadDivider(
      endInset: endInset,
      date: showDate ? timestamp : null,
    ));
  }
  lines.add(messageWidget);
  last = timestamp;
  addCalls(callsAfter);
  return KeyedSubtree(
    key: ValueKey<Object>(rowKey),
    child: lines.length > 1
        ? Column(
            mainAxisSize: MainAxisSize.min,
            // STRETCH, not the default centre: a grouped continuation
            // shrink-wraps, and this Column exists only because the row
            // carries a separator, so centring would push it mid-pane.
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: lines,
          )
        : messageWidget,
  );
}

/// The row a timeline mark draws as.
Widget dmTimelineMarkRow(DmTimelineMark mark) => switch (mark) {
      DmCallRecord call => CallRecordRow(record: call),
      NodeOfferView offer => NodeOfferNote(note: offer),
      _ => const SizedBox.shrink(),
    };

/// A conversation with calls or notes but no messages yet: those alone,
/// pinned to the bottom the way a message list is.
class CallRecordsOnly extends StatelessWidget {
  final List<DmTimelineMark> records;
  const CallRecordsOnly({super.key, required this.records});

  @override
  Widget build(BuildContext context) {
    final lines = <Widget>[];
    DateTime? last;
    for (final mark in records) {
      if (shouldShowDateSeparator(mark.placedAt, last)) {
        lines.add(DateSeparator(date: mark.placedAt));
      }
      lines.add(dmTimelineMarkRow(mark));
      last = mark.placedAt;
    }
    return SingleChildScrollView(
      reverse: true,
      padding: const EdgeInsets.only(bottom: HollowSpacing.sm),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: lines,
      ),
    );
  }
}

/// What an EMPTY message list shows: skeleton rows while the first read runs
/// (after a second, so a quick read shows nothing), a retry when it failed,
/// and [start] only once the read proved the conversation empty. A function,
/// not a widget, so [start] may watch providers in the caller's build.
Widget chatHistoryPlaceholder({
  required bool loaded,
  required bool failed,
  required VoidCallback onRetry,
  required Widget Function() start,
}) {
  if (failed) {
    return HollowEmptyState(
      glyph: LucideIcons.circleAlert,
      title: "These messages didn't load",
      action: HollowButton.ghost(
        touch: _isTouchForm,
        onPressed: onRetry,
        child: const Text('Try again'),
      ),
    );
  }
  if (!loaded) return const _ChatHistorySkeleton();
  return start();
}

/// The start of a DM with no messages: its calls and notes alone when there
/// are any.
Widget dmConversationStart({
  required List<DmTimelineMark> calls,
  required bool isSavedMessages,
  required String name,
}) {
  if (calls.isNotEmpty) return CallRecordsOnly(records: calls);
  if (isSavedMessages) {
    return const HollowEmptyState(
      glyph: LucideIcons.bookmark,
      title: 'Nothing saved yet',
      description: 'Notes and messages you keep for yourself land here.',
    );
  }
  return HollowEmptyState(
    glyph: LucideIcons.messageCircle,
    title: 'This is the start of your conversation with $name',
  );
}

/// The start of a channel with no messages.
Widget channelConversationStart(
  String channelName, {
  required String serverId,
  required String channelId,
  bool isVoice = false,
}) =>
    _ChannelConversationStart(
      channelName: channelName,
      serverId: serverId,
      channelId: channelId,
      isVoice: isVoice,
    );

class _ChannelConversationStart extends ConsumerWidget {
  final String channelName;
  final String serverId;
  final String channelId;
  final bool isVoice;
  const _ChannelConversationStart({
    required this.channelName,
    required this.serverId,
    required this.channelId,
    required this.isVoice,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    // Until the coverage is read (or when it cannot be), claim nothing about
    // where the channel starts: after a clear or a late join, other members
    // hold more.
    final coverage =
        ref.watch(channelHistoryCoverageProvider((serverId, channelId)));
    final windowed = !coverage.hasError &&
        coverage.hasValue &&
        coverage.value?.reason == HistoryReason.window &&
        !isVoice;
    // T5: older messages stay on other members' devices; one tap shows them from
    // memory, never stored here.
    final peek = windowed
        ? ref.watch(channelPeekProvider.select((m) => m[ChannelPeekNotifier.keyOf(serverId, channelId)]))
        : null;
    final told = switch (peek?.older) {
      PeekStatus.nobody => PeekCopy.nobody,
      PeekStatus.notKept => PeekCopy.notKept,
      PeekStatus.start => PeekCopy.start,
      PeekStatus.boundCleared => PeekCopy.cleared,
      _ => null,
    };
    return HollowEmptyState(
      glyph: isVoice ? LucideIcons.volume2 : LucideIcons.hash,
      title: isVoice ? 'Welcome to $channelName' : 'Welcome to #$channelName',
      // Only a device that keeps a window can peek, and not once the node said it may
      // not here: the action never sits on screen doing nothing.
      action: !windowed ||
              !ref.watch(peekWindowedProvider)() ||
              peek?.older == PeekStatus.start ||
              peek?.older == PeekStatus.unavailable
          ? null
          : HollowButton(
              loading: peek?.older == PeekStatus.loading,
              onPressed: () => ref
                  .read(channelPeekProvider.notifier)
                  .loadOlder(serverId, channelId, again: true),
              child: const Text(PeekCopy.showOlder),
            ),
      description: told ?? (coverage.hasError || !coverage.hasValue
          ? null
          : switch (coverage.value?.reason) {
              null => 'This is the beginning of the channel.',
              HistoryReason.cleared =>
                'Older messages were cleared from this device.',
              HistoryReason.joinedLater =>
                "Older messages aren't on this device yet.",
              HistoryReason.window =>
                "Older messages aren't kept on this device.",
              HistoryReason.retention =>
                "This server doesn't keep older messages.",
              HistoryReason.other => null,
            }),
    );
  }
}

/// Message rows at their final geometry, bottom-pinned like the list they
/// stand in for. Empty for the first second: a Timer, never a Ticker.
class _ChatHistorySkeleton extends StatefulWidget {
  const _ChatHistorySkeleton();

  @override
  State<_ChatHistorySkeleton> createState() => _ChatHistorySkeletonState();
}

class _ChatHistorySkeletonState extends State<_ChatHistorySkeleton> {
  Timer? _delay;
  bool _shown = false;

  static const _lineFractions = [0.55, 0.8, 0.4];

  @override
  void initState() {
    super.initState();
    _delay = Timer(const Duration(seconds: 1), () {
      if (mounted) setState(() => _shown = true);
    });
  }

  @override
  void dispose() {
    _delay?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    if (!_shown) return const SizedBox.shrink();
    return Align(
      alignment: Alignment.bottomLeft,
      child: Padding(
        padding: const EdgeInsets.symmetric(
          horizontal: HollowSpacing.lg,
          vertical: HollowSpacing.sm,
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            for (final fraction in _lineFractions)
              Padding(
                padding: const EdgeInsets.only(top: HollowSpacing.lg),
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    const HollowSkeleton.circle(kMessageAvatarSize),
                    const SizedBox(width: HollowSpacing.md),
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          const HollowSkeleton(
                              height: HollowSpacing.md,
                              width: HollowSpacing.xxxl * 2),
                          const SizedBox(height: HollowSpacing.sm),
                          FractionallySizedBox(
                            widthFactor: fraction,
                            child: const HollowSkeleton(
                                height: HollowSpacing.md),
                          ),
                        ],
                      ),
                    ),
                  ],
                ),
              ),
          ],
        ),
      ),
    );
  }
}

/// What a header's title keeps before its status may take any room.
const double _kTitleKeeps = 120;

/// Below this a header's status line would show only its mark: it goes instead.
const double _kStatusLeast = 96;

/// Height of every conversation header, DM, channel or meeting.
const double kChatHeaderHeight = 48;

/// The bar above a conversation: what it is on the left, its tools on the
/// right. One height, one title size and one button gap for DMs, channels and
/// meetings, so switching between them moves nothing.
///
/// [status] is for what has gone wrong or is in progress only (offline,
/// syncing, nobody else here); a healthy conversation says nothing.
class ChatHeaderBar extends StatelessWidget {
  final Widget leading;
  final String title;

  /// The person a DM's [title] names, so an id fallback keeps its ending.
  final String? titlePeerId;

  /// That person's chosen name colour, null = the neutral title.
  final NamePaint? titlePaint;
  final String? subtitle;
  final List<Widget> badges;
  final Widget? status;
  final List<Widget> actions;

  const ChatHeaderBar({
    super.key,
    required this.leading,
    required this.title,
    this.titlePeerId,
    this.titlePaint,
    this.subtitle,
    this.badges = const [],
    this.status,
    this.actions = const [],
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final subtitle = this.subtitle;
    return Container(
      height: kChatHeaderHeight,
      padding: const EdgeInsets.only(
        left: HollowSpacing.lg,
        right: HollowSpacing.md,
      ),
      decoration: BoxDecoration(
        color: hollow.surface,
        border: Border(bottom: BorderSide(color: hollow.border)),
      ),
      child: Row(
        children: [
          leading,
          const SizedBox(width: HollowSpacing.sm),
          Expanded(
            child: LayoutBuilder(builder: (context, box) {
              // The status gives way to the title: it ellipsizes inside what
              // the title leaves, and goes once even a short line won't fit.
              final room =
                  box.maxWidth - _kTitleKeeps - 2 * HollowSpacing.md;
              final status = this.status;
              return Row(
                children: [
                  Expanded(
                    child: Row(
                      children: [
                        Flexible(
                          child: Column(
                            mainAxisSize: MainAxisSize.min,
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              if (titlePeerId case final peerId?)
                                PeerNameText(
                                  name: title,
                                  peerId: peerId,
                                  paint: titlePaint,
                                  style: HollowTypography.subheading
                                      .copyWith(color: hollow.textPrimary),
                                )
                              else
                                NameText(
                                  title,
                                  paint: titlePaint ?? NamePaint([hollow.textPrimary]),
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: HollowTypography.subheading,
                                ),
                              if (subtitle != null && subtitle.isNotEmpty)
                                Text(
                                  subtitle,
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: HollowTypography.caption
                                      .copyWith(color: hollow.textSecondary),
                                ),
                            ],
                          ),
                        ),
                        for (final badge in badges) ...[
                          const SizedBox(width: HollowSpacing.sm),
                          badge,
                        ],
                      ],
                    ),
                  ),
                  if (status != null && room >= _kStatusLeast) ...[
                    const SizedBox(width: HollowSpacing.md),
                    ConstrainedBox(
                      constraints: BoxConstraints(maxWidth: room),
                      child: status,
                    ),
                    const SizedBox(width: HollowSpacing.md),
                  ],
                ],
              );
            }),
          ),
          for (var i = 0; i < actions.length; i++) ...[
            if (i > 0) const SizedBox(width: HollowSpacing.xs),
            actions[i],
          ],
        ],
      ),
    );
  }
}

/// One search hit under a chat's search field: who, when, and the text.
class ChatSearchResultRow extends StatelessWidget {
  final String name;
  final NamePaint namePaint;
  final DateTime time;
  final String text;
  final VoidCallback onTap;

  const ChatSearchResultRow({
    super.key,
    required this.name,
    required this.namePaint,
    required this.time,
    required this.text,
    required this.onTap,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Padding(
      padding: const EdgeInsets.only(top: HollowSpacing.xs),
      child: HollowPressable(
        subtle: true,
        onTap: onTap,
        borderRadius: BorderRadius.circular(hollow.radiusMd),
        hoverColor: hollow.elevated,
        padding: const EdgeInsets.symmetric(
          horizontal: HollowSpacing.sm,
          vertical: HollowSpacing.xs,
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              crossAxisAlignment: CrossAxisAlignment.baseline,
              textBaseline: TextBaseline.alphabetic,
              children: [
                Flexible(
                  child: NameText(
                    name,
                    paint: namePaint,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: HollowTypography.label,
                  ),
                ),
                const SizedBox(width: HollowSpacing.sm),
                Text(
                  conversationTimeLabel(time),
                  style: HollowTypography.caption
                      .copyWith(color: hollow.textTertiary),
                ),
              ],
            ),
            Text(
              text,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: HollowTypography.bodySmall
                  .copyWith(color: hollow.textPrimary),
            ),
          ],
        ),
      ),
    );
  }
}

/// Reply-target preview bar shown above the input while composing a reply.
class ChatReplyPreviewBar extends StatelessWidget {
  final String? senderName;
  final String? text;
  final String? imagePath;
  final VoidCallback onCancel;

  const ChatReplyPreviewBar({
    super.key,
    required this.senderName,
    required this.text,
    required this.imagePath,
    required this.onCancel,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final path = imagePath;
    return Container(
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.lg,
        vertical: HollowSpacing.sm,
      ),
      decoration: BoxDecoration(
        color: hollow.surface,
        border: Border(top: BorderSide(color: hollow.border)),
      ),
      child: Row(
        children: [
          Icon(LucideIcons.reply, size: 16, color: hollow.textTertiary),
          const SizedBox(width: HollowSpacing.sm),
          if (path != null && File(path).existsSync()) ...[
            ClipRRect(
              borderRadius: BorderRadius.circular(hollow.radiusXs),
              child: gifAwareImage(path,
                  width: HollowSpacing.xl, height: HollowSpacing.xl),
            ),
            const SizedBox(width: HollowSpacing.sm),
          ],
          Expanded(
            child: Text.rich(
              TextSpan(children: [
                TextSpan(
                  text: 'Replying to ',
                  style: HollowTypography.bodySmall
                      .copyWith(color: hollow.textSecondary),
                ),
                TextSpan(
                  text: senderName ?? '',
                  style: HollowTypography.bodySmall.copyWith(
                    color: hollow.textPrimary,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                if ((text ?? '').isNotEmpty)
                  TextSpan(
                    text: '  ${text!}',
                    style: HollowTypography.bodySmall
                        .copyWith(color: hollow.textTertiary),
                  ),
              ]),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
          ),
          HollowIconButton(
            icon: LucideIcons.x,
            label: 'Cancel reply',
            size: isTouchForm ? 44 : 28,
            onPressed: onCancel,
          ),
        ],
      ),
    );
  }
}

/// Staged link card area: a Hollow invite card for a hollow:// link, else the
/// OG preview card, and nothing when no URL is staged.
class StagedLinkArea extends StatelessWidget {
  final HollowLink? hollowLink;
  final String? previewUrl;
  final network_api.LinkPreviewRef? preview;
  final bool previewLoading;
  final VoidCallback onDismissHollowLink;
  final VoidCallback onDismissPreview;

  const StagedLinkArea({
    super.key,
    required this.hollowLink,
    required this.previewUrl,
    required this.preview,
    required this.previewLoading,
    required this.onDismissHollowLink,
    required this.onDismissPreview,
  });

  @override
  Widget build(BuildContext context) {
    final link = hollowLink;
    if (link != null) {
      return StagedHollowLinkCard(link: link, onDismiss: onDismissHollowLink);
    }
    final url = previewUrl;
    if (url != null) {
      return StagedLinkPreviewCard(
        url: url,
        preview: preview,
        loading: previewLoading,
        onDismiss: onDismissPreview,
      );
    }
    return const SizedBox.shrink();
  }
}

/// Input-bar container: flush against a preview or reply bar above so the two
/// borders do not double, separated by the standard border otherwise.
Widget chatInputBarShell(HollowTheme hollow,
    {required bool flushTop, required Widget child}) {
  return Container(
    padding: const EdgeInsets.symmetric(
      horizontal: HollowSpacing.md,
      vertical: HollowSpacing.sm,
    ),
    decoration: BoxDecoration(
      color: hollow.surface,
      border: Border(
        top: flushTop ? BorderSide.none : BorderSide(color: hollow.border),
      ),
    ),
    child: child,
  );
}

/// Height of every composer control, and of a one-line composer field.
const double kComposerHeight = 44;

/// The composer text field. Carries the chat text scale too, since reading at
/// 150% and typing the reply at 100% helps nobody. Its focus stays quiet: the
/// composer holds focus all the time and an accent ring would never go out.
Widget chatComposerField(
  HollowTheme hollow, {
  required EmoteComposerController controller,
  required FocusNode focusNode,
  required String hintText,
  required ValueChanged<String> onChanged,
  Widget? trailing,
  bool autofocus = true,
  TextInputAction? textInputAction,
  VoidCallback? onEditingComplete,
  EditableTextContextMenuBuilder? contextMenuBuilder,
}) {
  return ChatTextScale(
    child: HollowTextField(
      controller: controller,
      focusNode: focusNode,
      hintText: hintText,
      autofocus: autofocus,
      maxLines: 5,
      minLines: 1,
      maxLength: 4000,
      inputFormatters: [
        MessageByteLimitFormatter(measure: controller.wireByteLength),
      ],
      showCounter: false,
      quietFocus: true,
      style: (isTouchForm ? HollowTypography.bodyTouch : HollowTypography.body)
          .copyWith(color: hollow.textPrimary),
      trailing: trailing,
      onChanged: onChanged,
      textInputAction: textInputAction,
      onEditingComplete: onEditingComplete,
      contextMenuBuilder: contextMenuBuilder,
    ),
  );
}

/// The composer row: attach, the text with the one expression button inside
/// it, then the microphone, which becomes Send as soon as there is something
/// to send. Send is the only accent on the row, and only while it can act.
class ChatComposerRow extends StatelessWidget {
  final EmoteComposerController controller;
  final FocusNode focusNode;
  final String hintText;
  final ValueChanged<String> onChanged;
  final KeyEventResult Function(KeyEvent event) onKey;
  final LayerLink layerLink;

  /// Null hides attach (a conference is text only).
  final VoidCallback? onAttach;

  /// Null leaves Send in the mic's place for good.
  final VoidCallback? onRecord;

  /// Opens the expression picker, anchored to the button's own context.
  final void Function(BuildContext buttonContext) onExpressions;
  final VoidCallback onSend;

  /// A staged file or link counts as something to send.
  final bool hasStaged;

  /// Sits just before Send (the slow mode countdown).
  final Widget? beforeSend;

  /// Off on a phone, where focus raises the keyboard over half the chat.
  final bool autofocus;

  /// A touch composer's menu Paste stages images and copied files here
  /// (keyboards paste through the key handler instead).
  final void Function(List<PastedFile> files)? onPasteFiles;

  /// Whether [onKey] sends on Enter. Only then does the field declare
  /// [enterSubmitsAction]; a composer whose return adds a line (the mobile
  /// shell, also on a narrow desktop) keeps the newline key.
  final bool enterSends;

  const ChatComposerRow({
    super.key,
    required this.controller,
    required this.focusNode,
    required this.hintText,
    required this.onChanged,
    required this.onKey,
    required this.layerLink,
    required this.onExpressions,
    required this.onSend,
    this.onAttach,
    this.onRecord,
    this.hasStaged = false,
    this.beforeSend,
    this.autofocus = true,
    this.enterSends = false,
    this.onPasteFiles,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Row(
      crossAxisAlignment: CrossAxisAlignment.end,
      children: [
        if (onAttach != null) ...[
          HollowIconButton(
            icon: LucideIcons.plus,
            label: 'Attach a file',
            size: kComposerHeight,
            onPressed: onAttach,
          ),
          const SizedBox(width: HollowSpacing.sm),
        ],
        Expanded(
          child: CompositedTransformTarget(
            link: layerLink,
            child: Focus(
              onKeyEvent: (_, event) => onKey(event),
              child: chatComposerField(
                hollow,
                controller: controller,
                focusNode: focusNode,
                hintText: hintText,
                onChanged: onChanged,
                autofocus: autofocus,
                textInputAction: enterSends ? enterSubmitsAction : null,
                onEditingComplete: enterSends && enterSubmitsAction != null
                    ? () => runPlatformEnter(controller, onKey)
                    : null,
                contextMenuBuilder: onPasteFiles == null
                    ? null
                    : (context, state) => composerContextMenu(context, state,
                        onPasteFiles: onPasteFiles!),
                trailing: Padding(
                  padding: const EdgeInsets.only(right: HollowSpacing.xs),
                  child: Builder(
                    builder: (buttonContext) => HollowIconButton(
                      icon: LucideIcons.smile,
                      label: 'Emoji, GIFs and stickers',
                      onPressed: () => onExpressions(buttonContext),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
        const SizedBox(width: HollowSpacing.sm),
        if (beforeSend != null) ...[
          SizedBox(height: kComposerHeight, child: Center(child: beforeSend)),
          const SizedBox(width: HollowSpacing.sm),
        ],
        ValueListenableBuilder<TextEditingValue>(
          valueListenable: controller,
          builder: (context, value, _) {
            final ready = hasStaged || value.text.trim().isNotEmpty;
            if (!ready && onRecord != null) {
              return HollowIconButton(
                icon: LucideIcons.mic,
                label: 'Record a voice message',
                size: kComposerHeight,
                onPressed: onRecord,
              );
            }
            return HollowPressable(
              semanticLabel: 'Send message',
              onTap: ready ? onSend : null,
              disabled: !ready,
              borderRadius: BorderRadius.circular(hollow.radiusMd),
              backgroundColor: ready ? hollow.accent : null,
              child: SizedBox.square(
                dimension: kComposerHeight,
                child: Icon(
                  LucideIcons.send,
                  size: 20,
                  color: ready ? hollow.textOnAccent : hollow.textTertiary,
                ),
              ),
            );
          },
        ),
      ],
    );
  }
}

/// Floating pill that appears when scrolled away from the bottom.
class UnreadJumpPill extends StatelessWidget { // design-ignore: the unread jump pill, the one sanctioned pill shape
  final int count;
  final VoidCallback onTap;
  const UnreadJumpPill({super.key, required this.count, required this.onTap});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final label = count == 1 ? '1 new message' : '$count new messages';
    return HollowPressable(
      onTap: onTap,
      borderRadius: BorderRadius.circular(HollowRadius.pill),
      backgroundColor: hollow.accent,
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.md,
        vertical: HollowSpacing.xs + 2,
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(LucideIcons.arrowDown, size: 14, color: hollow.textOnAccent),
          const SizedBox(width: HollowSpacing.xs),
          Text(
            label,
            style: HollowTypography.bodySmall.copyWith(
              color: hollow.textOnAccent,
              fontWeight: FontWeight.w600,
            ),
          ),
        ],
      ),
    );
  }
}

/// What the pill counts of [unread]: the arrivals held back below [frozen], the
/// end of the [rows] on screen. A late post stands above them, and the pill only
/// leads down.
int unreadBelow(int unread, {required int rows, required int? frozen}) =>
    frozen == null ? 0 : math.min(unread, math.max(0, rows - frozen));

/// [UnreadJumpPill] fading in and out; a [count] of 0 hides it.
class UnreadJumpFade extends StatefulWidget {
  final int count;
  final VoidCallback onTap;

  const UnreadJumpFade(
      {super.key, required this.count, required this.onTap});

  @override
  State<UnreadJumpFade> createState() => _UnreadJumpFadeState();
}

class _UnreadJumpFadeState extends State<UnreadJumpFade> {
  // The last shown count, so the label does not read "0" on the way out.
  int _shown = 0;

  @override
  Widget build(BuildContext context) {
    final visible = widget.count > 0;
    if (visible) _shown = widget.count;
    return IgnorePointer(
      ignoring: !visible,
      child: AnimatedOpacity(
        opacity: visible ? 1.0 : 0.0,
        duration: HollowDurations.fast,
        curve: visible ? HollowCurves.enter : HollowCurves.exit,
        child: _shown == 0
            ? const SizedBox.shrink()
            : UnreadJumpPill(count: _shown, onTap: widget.onTap),
      ),
    );
  }
}

/// Collapses typing peer ids to MASTER identities, excluding every id that is
/// "us" and anyone we blocked.
///
/// Rust collapses a typist to master only while the sibling's device id is warm
/// in the resolver, so a raw DEVICE id can arrive and a bare
/// `master != myMaster` check would render a sibling as "you are typing". The
/// filter therefore excludes anything `sameIdentity` to us by any path.
Set<String> typingMastersFor(WidgetRef ref, Set<String> typingPeers) {
  final links = ref.watch(deviceLinkProvider);
  final myMaster = links.identityOf(ref.watch(identityProvider).peerId ?? '');
  final myDeviceIds =
      ref.watch(myDevicesProvider).map((d) => d.peerId).toSet();
  final myRunningDevice = ref.watch(localDevicePeerIdProvider).valueOrNull;
  bool isMe(String pid) =>
      links.identityOf(pid) == myMaster ||
      links.sameIdentity(pid, myMaster) ||
      myDeviceIds.contains(pid) ||
      (myRunningDevice != null && pid == myRunningDevice);
  final blocked = ref.watch(blockedUsersProvider);
  return typingPeers
      .where((pid) => !isMe(pid))
      .map((pid) => links.identityOf(pid))
      .where((master) => !blocked.contains(master))
      .toSet();
}

/// Who is typing: up to three names, each in its name colour, then "Several
/// people are typing".
class TypingIndicatorBar extends StatelessWidget {
  final List<String> names;

  /// The paint of each of [names], in order; missing ones are drawn neutral.
  final List<NamePaint> paints;

  const TypingIndicatorBar(
      {super.key, required this.names, this.paints = const []});

  /// The label's height; [TypingIndicatorHost] lets 8 px of it cross the seam.
  static const double height = 20;

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final style = HollowTypography.caption.copyWith(
      color: hollow.textSecondary,
      fontStyle: FontStyle.italic,
    );
    (String, NamePaint) named(int i) => (
          names[i],
          i < paints.length ? paints[i] : NamePaint([hollow.textSecondary]),
        );

    final Widget label = switch (names.length) {
      1 => NameLine(
          name: names[0], paint: named(0).$2, rest: ' is typing', style: style),
      2 => NameLine.several(
          names: [named(0), named(1)],
          joins: const [' and '],
          rest: ' are typing',
          style: style),
      3 => NameLine.several(
          names: [named(0), named(1), named(2)],
          joins: const [', ', ', and '],
          rest: ' are typing',
          style: style),
      _ => Text(
          'Several people are typing',
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: style,
        ),
    };

    return Container(
      height: height,
      padding: const EdgeInsets.symmetric(horizontal: HollowSpacing.sm),
      decoration: BoxDecoration(
        color: hollow.overlay,
        border: Border.all(color: hollow.border),
        borderRadius: BorderRadius.circular(hollow.radiusMd),
        boxShadow: HollowShadows.float,
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Flexible(child: label),
          const SizedBox(width: HollowSpacing.xs),
          TypingDots(color: hollow.textSecondary),
        ],
      ),
    );
  }
}

/// Floats [TypingIndicatorBar] across the top edge of [child] (the composer
/// and whatever sits on it) only while someone types.
///
/// It reserves no space, so neither the message list nor the composer moves.
/// It sits mostly above the seam, over the list's bottom padding, and stops
/// short of the composer field; it starts on the message text's edge.
class TypingIndicatorHost extends StatefulWidget {
  final List<String> names;

  /// The paint of each of [names] ([TypingIndicatorBar.paints]).
  final List<NamePaint> paints;
  final Widget child;

  const TypingIndicatorHost({
    super.key,
    required this.names,
    this.paints = const [],
    required this.child,
  });

  @override
  State<TypingIndicatorHost> createState() => _TypingIndicatorHostState();
}

class _TypingIndicatorHostState extends State<TypingIndicatorHost> {
  // Kept through the fade-out, then dropped so the dots stop watching the
  // shared ticker.
  List<String>? _shown;
  List<NamePaint> _shownPaints = const [];

  @override
  void initState() {
    super.initState();
    if (widget.names.isNotEmpty) {
      _shown = widget.names;
      _shownPaints = widget.paints;
    }
  }

  @override
  void didUpdateWidget(TypingIndicatorHost oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.names.isNotEmpty) {
      _shown = widget.names;
      _shownPaints = widget.paints;
    } else if (HollowDurations.animationsDisabled) {
      _shown = null;
    }
  }

  @override
  Widget build(BuildContext context) {
    final visible = widget.names.isNotEmpty;
    final shown = _shown;
    return Stack(
      clipBehavior: Clip.none,
      children: [
        widget.child,
        // Always mounted at zero opacity so an arrival fades in; an implicit
        // animation built already visible would pop.
        Positioned(
            left: HollowSpacing.lg + kMessageIndent,
            right: HollowSpacing.lg,
            top: -TypingIndicatorBar.height + HollowSpacing.sm,
            child: IgnorePointer(
              child: Align(
                alignment: Alignment.centerLeft,
                child: AnimatedOpacity(
                  opacity: visible ? 1.0 : 0.0,
                  duration: visible ? HollowDurations.fast : HollowDurations.exit,
                  curve: visible ? HollowCurves.enter : HollowCurves.exit,
                  onEnd: () {
                    if (!visible && mounted) setState(() => _shown = null);
                  },
                  child: shown == null
                      ? const SizedBox.shrink()
                      : TypingIndicatorBar(names: shown, paints: _shownPaints),
                ),
              ),
            ),
          ),
      ],
    );
  }
}

/// Animated bouncing dots for typing indicators, on the shared ticker rather
/// than a controller per instance.
class TypingDots extends StatelessWidget {
  final Color color;

  const TypingDots({super.key, required this.color});

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<double>(
      valueListenable: SharedTickers.instance.typingDots,
      builder: (context, value, _) {
        return Row(
          mainAxisSize: MainAxisSize.min,
          spacing: HollowSpacing.xxs,
          children: List.generate(3, (i) {
            final delay = i * 0.2;
            final t = (value - delay).clamp(0.0, 1.0);
            final bounce = t < 0.5
                ? (t * 2)
                : (1 - (t - 0.5) * 2);
            return Container(
              width: 4,
              height: 4,
              decoration: BoxDecoration(
                color: color.withValues(alpha: 0.4 + bounce * 0.6),
                shape: BoxShape.circle,
              ),
            );
          }),
        );
      },
    );
  }
}
