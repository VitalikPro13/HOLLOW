import 'package:hollow/src/core/providers/hidden_channels_provider.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/ui/chat/attachment_actions.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';
import 'package:hollow/src/ui/chat/save_asset_action.dart';
import 'package:hollow/src/ui/chat/expression_manage.dart';
import 'dart:async';
import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:hollow/src/ui/components/emoji_glyph.dart';
import 'package:hollow/src/core/providers/relay_denial_provider.dart';
import 'package:hollow/src/core/providers/service_providers.dart';
import 'package:hollow/src/core/providers/sibling_call_provider.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/message_limits.dart';
import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/call_record.dart';
import 'package:hollow/src/core/providers/call_records_provider.dart';
import 'package:hollow/src/core/message_preview.dart';
import 'package:hollow/src/core/reduce_motion.dart';
import 'package:hollow/src/core/services/channel_topic_service.dart';
import 'package:hollow/src/core/time_labels.dart';
import 'package:hollow/src/core/providers/background_provider.dart';
import 'package:hollow/src/core/album_grouping.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/moderation_format.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/channel_on_screen_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/local_nickname_provider.dart';
import 'package:hollow/src/core/providers/relay_domain_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/ui/chat/channel_paging.dart';
import 'package:hollow/src/ui/chat/dm_paging.dart';
import 'package:hollow/src/core/providers/dm_older_progress_provider.dart';
import 'package:hollow/src/ui/chat/channel_peek_section.dart';
import 'package:hollow/src/ui/chat/relay_denied_notice.dart';
import 'package:hollow/src/ui/dialogs/report_user_dialog.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/ui/chat/blocked_conversation_notice.dart';
import 'package:hollow/src/core/providers/post_mentions_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/saved_messages_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/ui/storage_node/node_link_status.dart';
import 'package:hollow/src/ui/storage_node/node_offer_card.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/typing_provider.dart';
import 'package:hollow/src/core/providers/unread_marker_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/theme/hollow_shadows.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/core/providers/link_preview_settings_provider.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/chat/album_bubble.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';
import 'package:hollow/src/ui/chat/composer_draft_keeper.dart';
import 'package:hollow/src/core/providers/composer_insert_provider.dart';
import 'package:hollow/src/ui/chat/expression_picker.dart';
import 'package:hollow/src/ui/chat/staged_attachments.dart';
import 'package:hollow/src/ui/chat/hollow_link_utils.dart';
import 'package:hollow/src/ui/chat/message_bubble.dart';
import 'package:hollow/src/ui/chat/channel_message_bubble.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:hollow/src/ui/chat/clipboard_paste.dart' show PastedFile;
import 'package:hollow/src/ui/chat/emote_composer.dart';
import 'package:hollow/src/ui/chat/emote_image.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/ui/components/connection_progress.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/server_name_text.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/components/conversation_row.dart';
import 'package:hollow/src/ui/components/long_press_message.dart';
import 'package:hollow/src/ui/components/saved_messages_avatar.dart';
import 'package:hollow/src/ui/components/verified_mark.dart';
import 'package:hollow/src/core/providers/verified_peers_provider.dart';
import 'package:hollow/src/ui/chat/viewport_file_sweep.dart';
import 'package:hollow/src/ui/chat/voice_recorder_bar.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/media/media_item.dart';
import 'package:hollow/src/ui/media/media_viewer_scope.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/ui/components/identity_destroyed_banner.dart';
import 'package:hollow/src/ui/components/security_alert_banner.dart';
import 'package:hollow/src/ui/components/status_dot.dart';
import 'package:hollow/src/ui/dialogs/message_proof_dialog.dart';
import 'package:hollow/src/ui/mobile/channel_on_screen_route.dart';
import 'package:hollow/src/ui/mobile/leave_with_server.dart';
import 'package:hollow/src/ui/mobile/mobile_keyboard_panel.dart';
import 'package:hollow/src/ui/mobile/mobile_call_chrome.dart';
import 'package:hollow/src/ui/call/call_actions.dart' show startDmCallFlow;
import 'package:hollow/src/ui/chat/pinned_messages.dart';
import 'package:hollow/src/ui/components/hollow_list_row.dart';
import 'package:hollow/src/ui/components/peer_id_text.dart';
import 'package:hollow/src/ui/mobile/mobile_member_panel.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:hollow/src/ui/mobile/phone_keyboard.dart';
import 'package:hollow/src/ui/mobile/mobile_notification_banner.dart';
import 'package:hollow/src/ui/mobile/mobile_minimised_call.dart';
import 'package:hollow/src/ui/mobile/mobile_message_actions.dart';
import 'package:hollow/src/ui/mobile/mobile_profile_sheet.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/pinned_provider.dart';
import 'package:hollow/src/core/providers/sync_progress_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/services/push_notification_service.dart';
import 'package:hollow/src/ui/shell/clock_skew_banner.dart';
import 'package:hollow/src/ui/shell/system_status_banner.dart';
import 'package:hollow/src/core/services/voice_message_recorder.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/chat/older_history_line.dart';
import 'package:hollow/src/ui/chat/server_recovery_notices.dart';
import 'package:hollow/src/ui/components/wallpaper_backdrop.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';
import 'package:hollow/src/core/services/picked_copies.dart';

/// Wire prefix marking a message whose text is a file token (no copyable text).
const String _kFilePrefix = '[file:';

/// Display name given to recorded voice notes.
const String _kVoiceMessageName = 'Voice message.ogg';

class MobileChatRoute extends ConsumerStatefulWidget {
  /// The RouteSettings name every push site tags its route with. A notification
  /// tap popUntils past any chat route already on the stack, so chats never
  /// stack on each other.
  static const String routeName = 'mobile-chat';

  final String? peerId;
  final String? serverId;
  final String? channelId;
  final String? channelName;

  const MobileChatRoute({
    super.key,
    this.peerId,
    this.serverId,
    this.channelId,
    this.channelName,
  });

  bool get isDm => peerId != null;

  @override
  ConsumerState<MobileChatRoute> createState() => _MobileChatRouteState();
}

class _MobileChatRouteState extends ConsumerState<MobileChatRoute>
    with
        ComposerDraftKeeper<MobileChatRoute>,
        ChannelOnScreenRoute<MobileChatRoute> {
  @override
  ScreenChannel? get onScreenChannel => widget.isDm || _isConference
      ? null
      : (serverId: widget.serverId!, channelId: widget.channelId!);

  @override
  String get draftScope => widget.isDm
      ? ComposerInsert.dmScope(
          ref.read(deviceLinkProvider).identityOf(widget.peerId!))
      : ComposerInsert.channelScope(widget.serverId!, widget.channelId!);

  @override
  EmoteComposerController get draftComposer => _controller;

  final _controller = EmoteComposerController();
  final _composerLink = LayerLink();
  final _focusNode = OnTopFocusNode();
  final _scrollController = ItemScrollController();
  final _positionsListener = ItemPositionsListener.create();

  String? _replyToMessageId;
  String? _replyToText;
  String? _replyToSenderName;
  String? _editingMessageId;
  final _editController = TextEditingController();
  final _editFocusNode = OnTopFocusNode();
  DateTime? _lastTypingSent;
  /// Slow mode: earliest time the next send is allowed (null = no cooldown).
  DateTime? _slowModeReadyAt;
  Timer? _slowModeTimer;
  bool _isInAutoScrollZone = true;
  List<StagedAttachment> _staged = const [];
  static final RegExp _urlRegex = RegExp(r'(?:https?|hollow)://[^\s<>"' "'" r')\]}]+');
  String? _stagedPreviewUrl;
  network_api.LinkPreviewRef? _stagedPreview;
  bool _stagedPreviewLoading = false;
  HollowLink? _stagedHollowLink;
  /// Sent-before-the-fetch-landed bookkeeping (issue #45).
  final LatePreviewAttacher _latePreview = LatePreviewAttacher();
  Timer? _urlDebounce;
  bool _isRecordingVoice = false;
  bool _searchOpen = false;

  // @mention autocomplete, server channels only.
  List<_MobileMentionCandidate> _mentionCandidates = [];
  int _mentionAtPosition = -1;

  // `:` shortcode autocomplete, in the same panel pattern as mentions.
  List<EmoteSuggestion> _emoteCandidates = [];
  int _emoteColonPos = -1;

  String get _channelKey => '${widget.serverId}:${widget.channelId}';
  final _searchController = TextEditingController();
  final _searchFocusNode = OnTopFocusNode();
  final _search = ChatSearchResults<storage_api.StoredChannelMessage>();
  final _dmSearch = ChatSearchResults<storage_api.StoredMessage>();
  int? _highlightIndex;

  /// A meeting's chat: memory only, never stored.
  bool get _isConference => widget.serverId?.startsWith('conf:') ?? false;

  /// The first history read: until it lands the list shows no empty state, and
  /// a failed read offers a retry instead of "nothing here".
  bool _historyLoaded = false;
  bool _historyFailed = false;

  /// True between deactivate() and activate() or unmount. A popped route's
  /// callbacks still fire during the pop frame, and `mounted` stays true on a
  /// deactivated element while `ref.read` there throws, so callbacks bail on
  /// this flag instead.
  bool _routeDeactivated = false;

  @override
  void deactivate() {
    _routeDeactivated = true;
    super.deactivate();
  }

  @override
  void activate() {
    super.activate();
    _routeDeactivated = false;
  }

  @override
  void initState() {
    super.initState();
    _positionsListener.itemPositions.addListener(_checkAutoScroll);
    if (widget.isDm) {
      _initDmOpen();
    } else {
      _initChannelOpen();
    }
  }

  void _initDmOpen() {
    PickedCopies.chatOpened(widget.peerId!);
    // Clear the stacked push lines so the next message starts a fresh stack.
    clearNotificationLines(widget.peerId!);
    // Takes the group summary with it when this was the last one; a bare
    // cancel() would leave an empty "Hollow" group header.
    dismissPeerNotification(widget.peerId!);
    // A lingering in-app card would replay in the next chat opened. Post-frame,
    // because dismissing it writes provider state and this route is pushed
    // during a tap-handler frame.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      ref.read(systemNotificationProvider.notifier).dismissDm(widget.peerId!);
    });
    _dmPager = DmPager(
      peerId: widget.peerId!,
      notifier: () => ref.read(chatProvider.notifier),
      raw: () => ref.read(chatProvider)[widget.peerId!] ?? const [],
      positions: _positionsListener,
      alive: () => mounted && !_routeDeactivated,
    );
    _loadDmHistory();
    // Re-request files whose bytes never arrived, from the friend or an online
    // sibling.
    ref.read(eventStreamProvider.notifier)
        .requestMissingDmFilesOnOpen(widget.peerId!);
  }

  /// Scroll-up paging from this device's rows; none for RAM-only meeting chat.
  ChannelPager? _pager;

  /// A DM's scroll-up paging.
  DmPager? _dmPager;
  ChannelChatNotifier? _chats;
  String? _reader() => _pager?.readerRowId();

  ChannelWindow get _window => widget.isDm
      ? const ChannelWindow()
      : ref.read(channelWindowProvider)[_channelKey] ?? const ChannelWindow();

  void _initChannelOpen() {
    if (!_isConference) {
      final chats = ref.read(channelChatProvider.notifier)
        ..paneOpened(widget.serverId!, widget.channelId!, reader: _reader);
      _chats = chats;
      _pager = ChannelPager(
        serverId: widget.serverId!,
        channelId: widget.channelId!,
        notifier: () => ref.read(channelChatProvider.notifier),
        window: () => _window,
        raw: () => ref.read(channelChatProvider)[_channelKey] ?? const [],
        display: (rows) => _displayMessages<ChannelChatMessage>(rows),
        scroll: _scrollController,
        positions: _positionsListener,
        alive: () => mounted && !_routeDeactivated,
        peek: PeekHooks(
          rows: () => _peek?.rows ?? const [],
          detached: () => _peek?.detached ?? false,
          older: () => ref.read(channelPeekProvider.notifier).loadOlder(widget.serverId!, widget.channelId!),
          newer: () => ref.read(channelPeekProvider.notifier).loadNewer(widget.serverId!, widget.channelId!),
          trim: (start, end) => ref.read(channelPeekProvider.notifier).trim(widget.serverId!, widget.channelId!, start, end),
        ),
      );
    }
    // Clear the accumulated push lines and the OS banner, group summary
    // included when this was the last one.
    dismissChannelNotification(widget.serverId!, widget.channelId!);
    // Post-frame, because dismissing the in-app card writes provider state.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      ref
          .read(systemNotificationProvider.notifier)
          .dismissChannel(widget.serverId!, widget.channelId!);
    });
    // The Chats tab often has NO selected server, so `channelListProvider` can
    // be stale and a re-opened chat would read an old posting or visibility
    // value. Desktop never hits this: its shell keeps these providers live.
    // `ref.invalidate` touches the ProviderScope inherited widget, which is not
    // available until AFTER initState, so it is deferred one frame.
    ref.read(channelListProvider.notifier).loadForServer(widget.serverId!);
    ref.read(channelLayoutProvider.notifier).loadForServer(widget.serverId!);
    // On EVERY open, at route level, so no entry point misses the channel's
    // relay ring catch-up. The helper is node-safe, because a cold-start push
    // tap opens this route before start_node() completes.
    subscribeChannelTopics(
        serverId: widget.serverId!, channelIds: [widget.channelId!]);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      ref.invalidate(myRoleProvider(widget.serverId!));
      ref.invalidate(myPermissionsProvider(widget.serverId!));
    });
    _loadChannelHistory();
  }

  Future<void> _loadDmHistory() async {
    final ok = await ref.read(chatProvider.notifier).loadHistory(widget.peerId!);
    if (!mounted || _routeDeactivated) return;
    setState(() {
      _historyLoaded = true;
      _historyFailed = !ok;
    });
    _jumpToBottom();
    _markSeen();
  }

  Future<void> _loadChannelHistory() async {
    final ok = await ref.read(channelChatProvider.notifier).loadHistory(
          widget.serverId!,
          widget.channelId!,
          reopen: true,
        );
    if (!mounted || _routeDeactivated) return;
    await _pager?.revealPastHidden();
    if (!mounted || _routeDeactivated) return;
    ref
        .read(pinnedProvider.notifier)
        .loadPins(widget.serverId!, widget.channelId!);
    setState(() {
      _historyLoaded = true;
      _historyFailed = !ok;
    });
    _jumpToBottom();
    _markSeen();
    // The route remounts per open, so the pill state is gone while the history
    // the cooldown derives from is not.
    _recomputeSlowMode();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _fileSweep?.onMoved();
    });
  }

  void _retryHistory() {
    setState(() {
      _historyLoaded = false;
      _historyFailed = false;
    });
    widget.isDm ? _loadDmHistory() : _loadChannelHistory();
  }

  @override
  void dispose() {
    unawaited(forgetPickedCopies(_staged));
    if (widget.isDm) unawaited(PickedCopies.chatClosed(widget.peerId!));
    _pager?.dispose();
    _dmPager?.dispose();
    _chats?.paneClosed(widget.serverId!, widget.channelId!, reader: _reader);
    _fileSweep?.dispose();
    _urlDebounce?.cancel();
    _latePreview.disarm();
    _slowModeTimer?.cancel();
    _controller.dispose();
    _focusNode.dispose();
    _editController.dispose();
    _editFocusNode.dispose();
    _searchController.dispose();
    _searchFocusNode.dispose();
    super.dispose();
  }

  void _checkAutoScroll() {
    // The positions notifier stays attached until dispose and can fire during
    // the pop frame, where the ref.reads below would crash.
    if (!mounted || _routeDeactivated) return;
    // Reversed list: "at bottom" is "index 0 visible", which no burst of
    // arrivals can change.
    final positions = _positionsListener.itemPositions.value;
    if (positions.isEmpty) return;
    _fileSweep?.onMoved();
    _pager?.onPositions();
    _dmPager?.onPositions();
    final minIndex =
        positions.map((p) => p.index).reduce((a, b) => a < b ? a : b);
    final wasInZone = _isInAutoScrollZone;
    // A window that let its newest rows go ends short of the newest message.
    _isInAutoScrollZone = minIndex <= 0 && !_window.detached;
    if (wasInZone != _isInAutoScrollZone) {
      setState(() {});
      if (_isInAutoScrollZone) {
        // Reached the bottom: release the freeze, and snap to the true newest
        // row if anything was held back.
        final count = _conversationLength();
        if (_frozenLen != null && count > _frozenLen!) {
          _jumpToBottom();
        } else {
          _frozenLen = null;
        }
        _markSeen();
      } else {
        // Left the bottom: freeze the display so arrivals cannot shift the
        // reading position.
        _frozenLen ??= _conversationLength();
      }
    }
  }

  /// Non-null while the user is scrolled up: display list capped here.
  int? _frozenLen;

  /// Albums of the lists last displayed, for the rows built from them.
  AlbumCollapse<ChatMessage> _dmAlbums = collapseDmAlbums(const []);
  AlbumCollapse<ChannelChatMessage> _channelAlbums =
      collapseChannelAlbums(const [], identityOf: (id) => id);

  /// Anchor message id for every album item of this conversation.
  Map<String, String> get _albumAnchors => widget.isDm
      ? _dmAlbums.anchorIdByItemId
      : _channelAlbums.anchorIdByItemId;

  /// The messages currently displayed: the frozen prefix while scrolled up,
  /// with every album folded into its first item.
  List<T> _displayMessages<T>(List<T> messages) {
    final frozen = _frozenLen;
    final visible = (frozen == null || messages.length <= frozen)
        ? messages
        : messages.sublist(0, frozen);
    if (visible is List<ChatMessage>) {
      _dmAlbums = collapseDmAlbums(visible as List<ChatMessage>);
      return _dmAlbums.display as List<T>;
    }
    if (visible is List<ChannelChatMessage>) {
      // After the freeze cap, which counts the raw list: a blocked author's
      // posts stay stored and come back on unblock.
      final blocked = ref.read(blockedUsersProvider);
      final identityOf = ref.read(deviceLinkProvider).identityOf;
      final shown = (visible as List<ChannelChatMessage>)
          .where((m) => !blocked.contains(identityOf(m.senderId)))
          .toList();
      _channelAlbums = collapseChannelAlbums(shown, identityOf: identityOf);
      // T5: the peeked rows above the saved ones (their freeze cut and albums untouched).
      return withPeekedRows(
        ref,
        serverId: widget.serverId!,
        channelId: widget.channelId!,
        savedDisplay: _channelAlbums.display,
        savedRaw: messages as List<ChannelChatMessage>,
        savedAtTop: _window.olderDone || messages.isEmpty,
      ) as List<T>;
    }
    return visible;
  }

  /// This channel's peek past what the device keeps (T5), if any.
  ChannelPeek? get _peek => widget.isDm ? null : ref.read(channelPeekProvider)[_channelKey];

  int _conversationLength() => widget.isDm
      ? (ref.read(chatProvider)[widget.peerId!]?.length ?? 0)
      : (ref.read(channelChatProvider)[_channelKey]?.length ?? 0);

  /// Not [late] where the person only saw the bottom ([UnreadNotifier.markDmSeen]).
  void _markSeen({bool late = true}) {
    // Away is not reading: what lands now stays unread until the person is
    // back, as on desktop with an unfocused window.
    if (ref.read(appLifecycleProvider).isBackground) return;
    if (widget.isDm) {
      final msgs = ref.read(chatProvider)[widget.peerId!];
      final latestId = msgs != null && msgs.isNotEmpty ? msgs.last.messageId : null;
      ref
          .read(unreadProvider.notifier)
          .markDmSeen(widget.peerId!, latestId, late: late, inFront: true);
    } else {
      final latestId = ref
          .read(channelChatProvider.notifier)
          .latestIdOf(widget.serverId!, widget.channelId!);
      ref.read(unreadProvider.notifier).markChannelSeen(
          widget.serverId!, widget.channelId!, latestId);
    }
  }

  /// `14:05` today, then words: never `9/17`, which reads as another day in
  /// half the world.
  String _formatTime(DateTime dt) => conversationTimeLabel(dt);

  void _jumpToBottom() {
    if (_frozenLen != null) setState(() => _frozenLen = null);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_scrollController.isAttached) return;
      _scrollController.jumpTo(index: 0, alignment: 0.0);
    });
  }

  /// [index] is CHRONOLOGICAL (0 = oldest); the conversion to the reversed
  /// builder index happens here, in one place.
  void _scrollToMessage(int index) {
    if (!_scrollController.isAttached) return;
    final count = _displayLength();
    if (index < 0 || index >= count) return;
    setState(() => _highlightIndex = index);
    _scrollToBuilderIndex(
      count - 1 - index,
      alignment: 0.6,
      duration: HollowDurations.normal,
    );
    Future.delayed(const Duration(milliseconds: 1500), () {
      if (mounted) setState(() => _highlightIndex = null);
    });
  }

  /// A jump under Reduce motion, read live at the call.
  void _scrollToBuilderIndex(
    int index, {
    required double alignment,
    required Duration duration,
  }) {
    if (ReduceMotionController.instance.isReduced) {
      _scrollController.jumpTo(index: index, alignment: alignment);
      return;
    }
    _scrollController.scrollTo(
      index: index,
      alignment: alignment,
      duration: duration,
      curve: HollowCurves.enter,
    );
  }

  int _displayLength() => widget.isDm
      ? _displayMessages(
              ref.read(chatProvider)[widget.peerId!] ?? const <ChatMessage>[])
          .length
      : _displayMessages(ref.read(channelChatProvider)[_channelKey] ??
              const <ChannelChatMessage>[])
          .length;

  Future<void> _onSearch(String query) {
    void apply(VoidCallback change) {
      if (mounted && !_routeDeactivated) setState(change);
    }

    if (widget.isDm) {
      return _dmSearch.run(
        query,
        (q) => storage_api.searchDmMessages(
            peerId: widget.peerId!, query: q, limit: 20),
        apply,
      );
    }
    return _search.run(
      query,
      (q) async => _isConference
          ? searchLoadedChannelMessages(
              ref.read(channelChatProvider)[_channelKey] ?? const [],
              q,
              serverId: widget.serverId!,
              channelId: widget.channelId!,
            )
          : storage_api.searchChannelMessages(
              serverId: widget.serverId!,
              channelId: widget.channelId!,
              query: q,
              limit: 20,
            ),
      apply,
    );
  }

  /// Bottom snap, INSTANT: an animated scroll renders the new row and then
  /// glides to it, which reads as a jump followed by a move.
  void _scrollToBottom() {
    if (_window.detached) {
      // The newest rows load first; the window's reset brings this back.
      ref
          .read(channelChatProvider.notifier)
          .resetToNewest(widget.serverId!, widget.channelId!)
          .catchError((_) {});
      return;
    }
    _jumpToBottom();
    _markSeen();
  }

  void _startEditing(String messageId) {
    setState(() {
      _editingMessageId = messageId;
      _editSeededFor = null;
    });
    // After the keyboard has animated in, or the editor sits behind it.
    Future.delayed(const Duration(milliseconds: 300), () {
      if (!mounted || !_scrollController.isAttached) return;
      int index = -1;
      if (widget.isDm) {
        final msgs = _displayMessages(
            ref.read(chatProvider)[widget.peerId!] ?? const <ChatMessage>[]);
        index = msgs.indexWhere((m) => m.messageId == messageId);
      } else {
        final msgs = _displayMessages(
            ref.read(channelChatProvider)[_channelKey] ??
                const <ChannelChatMessage>[]);
        index = msgs.indexWhere((m) => m.messageId == messageId);
      }
      if (index >= 0) {
        // Chronological to reversed builder index; alignment measures from
        // the BOTTOM edge under reverse:true.
        _scrollToBuilderIndex(
          _displayLength() - 1 - index,
          alignment: 0.7,
          duration: HollowDurations.fast,
        );
      }
    });
  }

  void _onTextChanged(String text) {
    _urlDebounce?.cancel();
    _urlDebounce = Timer(const Duration(milliseconds: 600), _detectUrl);

    // Channels only: a DM has a single recipient.
    if (!widget.isDm) _updateMentionAutocomplete(text);
    _updateEmoteAutocomplete(text);

    if (text.isEmpty) return;
    final now = DateTime.now();
    if (_lastTypingSent != null && now.difference(_lastTypingSent!).inSeconds < 3) return;
    _lastTypingSent = now;
    if (widget.isDm) {
      network_api
          .sendTypingIndicator(serverId: '', channelId: widget.peerId!)
          .catchError((_) {});
    } else {
      // The same path the desktop pane uses, so a phone shows as typing in a
      // server channel too.
      network_api.sendTypingIndicator(
        serverId: widget.serverId!,
        channelId: widget.channelId!,
      ).catchError((_) {});
    }
  }

  /// Rebuilds the mention panel from the token the cursor sits in: server
  /// members plus @everyone, matching the desktop pane.
  void _updateMentionAutocomplete(String text) {
    final cursor = _controller.selection.baseOffset;
    if (cursor < 0 || widget.serverId == null) {
      _dismissMention();
      return;
    }
    final atPos = _mentionAtPosFor(text, cursor);
    if (atPos < 0) {
      _dismissMention();
      return;
    }

    final query = text.substring(atPos + 1, cursor).toLowerCase();
    setState(() {
      _mentionAtPosition = atPos;
      _mentionCandidates = _mentionCandidatesFor(query).take(6).toList();
    });
  }

  /// Position of the '@' opening the mention token the cursor sits in, or -1.
  /// The '@' must start the text or follow whitespace, and the token itself may
  /// not contain any.
  int _mentionAtPosFor(String text, int cursor) {
    for (int i = cursor - 1; i >= 0; i--) {
      final c = text[i];
      if (c == '@') {
        final boundary = i == 0 || text[i - 1] == ' ' || text[i - 1] == '\n';
        return boundary ? i : -1;
      }
      if (c == ' ' || c == '\n') return -1;
    }
    return -1;
  }

  List<_MobileMentionCandidate> _mentionCandidatesFor(String query) {
    final membersAsync = ref.read(serverMembersProvider(widget.serverId!));
    final profiles = ref.read(profileProvider);
    final nicknames = ref.read(serverNicknamesProvider(widget.serverId!));
    final candidates = <_MobileMentionCandidate>[];

    membersAsync.whenData((members) {
      for (final m in members) {
        final displayName = serverDisplayNameFor(
          profiles, m.peerId, nickname: nicknames[m.peerId] ?? '',
        );
        final serverNick = nicknames[m.peerId] ?? '';
        final profileName = profiles[m.peerId]?.displayName ?? '';
        final matches = query.isEmpty ||
            displayName.toLowerCase().startsWith(query) ||
            (serverNick.isNotEmpty &&
                serverNick.toLowerCase().startsWith(query)) ||
            (profileName.isNotEmpty &&
                profileName.toLowerCase().startsWith(query));
        if (matches) {
          candidates.add(_MobileMentionCandidate(
            peerId: m.peerId,
            displayName: displayName,
            sentName: publicNameForPeer(profiles[m.peerId], m.peerId,
                nickname: serverNick),
          ));
        }
      }
    });

    if (query.isEmpty || 'everyone'.startsWith(query)) {
      candidates.insert(0,
          const _MobileMentionCandidate(
              peerId: '', displayName: 'everyone', sentName: 'everyone'));
    }
    return candidates;
  }

  void _dismissMention() {
    if (_mentionCandidates.isEmpty && _mentionAtPosition < 0) return;
    setState(() {
      _mentionCandidates = [];
      _mentionAtPosition = -1;
    });
  }

  void _acceptMention(_MobileMentionCandidate candidate) {
    final text = _controller.text;
    final cursor = _controller.selection.baseOffset;
    if (_mentionAtPosition < 0 || cursor < _mentionAtPosition) {
      _dismissMention();
      return;
    }
    final replacement = '@${candidate.sentName} ';
    final newText = text.replaceRange(_mentionAtPosition, cursor, replacement);
    _controller.value = TextEditingValue(
      text: newText,
      selection: TextSelection.collapsed(
        offset: _mentionAtPosition + replacement.length,
      ),
    );
    _dismissMention();
  }

  /// Compact mention-candidate panel rendered just above the input bar.
  Widget _buildMentionPanel(HollowTheme hollow) {
    return Container(
      constraints: const BoxConstraints(maxHeight: 200),
      margin: const EdgeInsets.fromLTRB(
          HollowSpacing.sm, 0, HollowSpacing.sm, HollowSpacing.xs),
      decoration: BoxDecoration(
        color: hollow.overlay,
        borderRadius: BorderRadius.circular(hollow.radiusMd),
        border: Border.all(color: hollow.border),
        boxShadow: HollowShadows.float,
      ),
      child: ClipRRect(
        borderRadius: BorderRadius.circular(hollow.radiusMd),
        child: ListView.builder(
          shrinkWrap: true,
          padding: const EdgeInsets.symmetric(vertical: HollowSpacing.xs),
          itemCount: _mentionCandidates.length,
          itemBuilder: (ctx, i) {
            final c = _mentionCandidates[i];
            return HollowPressable(
              onTap: () => _acceptMention(c),
              padding: const EdgeInsets.symmetric(
                horizontal: HollowSpacing.sm,
                vertical: HollowSpacing.xs + 2,
              ),
              child: Row(
                children: [
                  if (c.peerId.isNotEmpty)
                    HollowAvatar(peerId: c.peerId, size: 26)
                  else
                    Container(
                      width: 26,
                      height: 26,
                      decoration: hollow.avatarDisc(
                          26, hollow.accent.withValues(alpha: 0.2)),
                      child: Icon(LucideIcons.atSign,
                          size: 15, color: hollow.accent),
                    ),
                  const SizedBox(width: HollowSpacing.sm),
                  Expanded(
                    child: Text(
                      c.displayName,
                      style: HollowTypography.bodySmall.copyWith(
                        color: hollow.textPrimary,
                        fontWeight: FontWeight.w600,
                      ),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                ],
              ),
            );
          },
        ),
      ),
    );
  }

  List<ComposerEmote> _composerEmotes() => [
        if (widget.serverId != null)
          for (final e in ref
                  .read(serverEmotesProvider(widget.serverId!))
                  .valueOrNull ??
              const [])
            ComposerEmote(e.name, e.hash),
        for (final e in ref.read(personalEmotesProvider).valueOrNull ?? const [])
          ComposerEmote(e.name, e.hash),
      ];

  void _updateEmoteAutocomplete(String text) {
    final scan = scanEmoteShortcode(
      text: text,
      cursor: _controller.selection.baseOffset,
      emotes: _composerEmotes(),
    );
    if (scan == null) {
      _dismissEmotePanel();
      return;
    }
    setState(() {
      _emoteColonPos = scan.colonPos;
      _emoteCandidates = scan.suggestions;
    });
  }

  void _dismissEmotePanel() {
    if (_emoteCandidates.isEmpty && _emoteColonPos < 0) return;
    setState(() {
      _emoteCandidates = [];
      _emoteColonPos = -1;
    });
  }

  void _acceptEmote(EmoteSuggestion suggestion) {
    acceptEmoteSuggestion(
      controller: _controller,
      colonPos: _emoteColonPos,
      suggestion: suggestion,
    );
    _dismissEmotePanel();
  }

  /// Compact emote-candidate panel above the input bar.
  Widget _buildEmotePanel(HollowTheme hollow) {
    return Container(
      constraints: const BoxConstraints(maxHeight: 200),
      margin: const EdgeInsets.fromLTRB(
          HollowSpacing.sm, 0, HollowSpacing.sm, HollowSpacing.xs),
      decoration: BoxDecoration(
        color: hollow.overlay,
        borderRadius: BorderRadius.circular(hollow.radiusMd),
        border: Border.all(color: hollow.border),
        boxShadow: HollowShadows.float,
      ),
      child: ClipRRect(
        borderRadius: BorderRadius.circular(hollow.radiusMd),
        child: ListView.builder(
          shrinkWrap: true,
          padding: const EdgeInsets.symmetric(vertical: HollowSpacing.xs),
          itemCount: _emoteCandidates.length,
          itemBuilder: (ctx, i) {
            final c = _emoteCandidates[i];
            return HollowPressable(
              onTap: () => _acceptEmote(c),
              padding: const EdgeInsets.symmetric(
                horizontal: HollowSpacing.sm,
                vertical: HollowSpacing.xs + 2,
              ),
              child: Row(
                children: [
                  SizedBox(
                    width: 26,
                    height: 26,
                    child: Center(
                      child: c.hash != null
                          ? EmoteImage(name: c.name, hash: c.hash!, size: 24)
                          : EmojiGlyph(c.char!, size: 20),
                    ),
                  ),
                  const SizedBox(width: HollowSpacing.sm),
                  Expanded(
                    child: Text(
                      c.hash != null ? ':${c.name}:' : c.name,
                      style: HollowTypography.bodySmall.copyWith(
                        color: hollow.textPrimary,
                        fontWeight: FontWeight.w600,
                      ),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                ],
              ),
            );
          },
        ),
      ),
    );
  }

  /// The channel's slow-mode interval, or 0 in a DM, when it is off, or for a
  /// Moderator and above.
  int get _effectiveSlowModeSecs {
    if (widget.isDm) return 0;
    final slow = ref
            .read(channelListProvider)[widget.channelId!]?.slowModeSecs ?? 0;
    if (slow == 0) return 0;
    final role =
        ref.read(myRoleProvider(widget.serverId!)).valueOrNull ?? 'member';
    const exempt = {'owner', 'admin', 'moderator'};
    return exempt.contains(role) ? 0 : slow;
  }

  bool get _channelMediaOnly => !widget.isDm &&
      (ref.read(channelListProvider)[widget.channelId!]?.mediaOnly ?? false);

  /// The slow-mode cooldown DERIVED from the loaded list, never widget state,
  /// so it survives a route re-open and always matches the Rust gate.
  DateTime? _derivedSlowModeReadyAt() {
    if (widget.isDm) return null;
    // While the window is far back, the newest own post it let go still counts.
    return slowModeReadyAfter(
        ref
            .read(channelChatProvider.notifier)
            .newestOwnAt(widget.serverId!, widget.channelId!),
        _effectiveSlowModeSecs);
  }

  /// True (and toasts) when the slow-mode cooldown blocks a send right now.
  bool _blockedBySlowMode() {
    final readyAt = _derivedSlowModeReadyAt();
    if (readyAt == null) return false;
    final remaining = readyAt.difference(DateTime.now());
    HollowToast.show(
      context,
      'Slow mode: wait ${remaining.inSeconds + 1}s before sending again',
      type: HollowToastType.info,
    );
    return true;
  }

  /// Re-derives the cooldown and keeps a 1s ticker running while it is active.
  /// Called on mount, on every message-list change and by the ticker itself.
  void _recomputeSlowMode() {
    if (!mounted) return;
    final ready = _derivedSlowModeReadyAt();
    if (ready != _slowModeReadyAt) {
      setState(() => _slowModeReadyAt = ready);
    }
    _slowModeTimer?.cancel();
    if (ready != null) {
      _slowModeTimer = Timer.periodic(const Duration(seconds: 1), (t) {
        if (!mounted) {
          t.cancel();
          return;
        }
        if (!DateTime.now().isBefore(_slowModeReadyAt ?? DateTime.now())) {
          t.cancel();
          _recomputeSlowMode();
        } else {
          setState(() {});
        }
      });
    }
  }

  Future<void> _handleSend({bool refocus = true}) async {
    _dismissEmotePanel();
    // Expand inline-emote placeholders to [e:name:hash] wire tokens.
    final text = _controller.expandedText().trim();
    final staged = _staged;
    final preview = _stagedPreview;
    // The card has to land after the send when the fetch is still running or
    // never started (issue #45); a file send has no preview slot on the wire.
    final wasLoading = _stagedPreviewLoading;
    final pendingUrl = staged.isNotEmpty
        ? null
        : pendingPreviewUrl(
            previewsEnabled: ref.read(linkPreviewsEnabledProvider),
            alreadyStaged: preview != null,
            stagedLoading: wasLoading,
            stagedUrl: _stagedPreviewUrl,
            text: text,
            urlRegex: _urlRegex,
          );

    if (text.isEmpty && staged.isEmpty) return;
    if (_blockedBySlowMode()) return;
    if (!_passesMediaOnlyGate(staged)) return;
    final refusal = composerSendRefusal(text);
    if (refusal != null) {
      HollowToast.show(context, refusal, type: HollowToastType.error);
      return;
    }
    _controller.clear();
    _lastTypingSent = null;
    if (refocus) _focusNode.requestFocus();
    final replyMid = _replyToMessageId;
    final replyText = _replyToText;
    final replySender = _replyToSenderName;
    _urlDebounce?.cancel();
    _clearComposerState();

    if (staged.isNotEmpty) {
      await _sendFiles(staged,
          caption: text, errorToast: "A file didn't send. Try again.");
    } else {
      // The provider adds the bubble only AFTER the network send, so a failure
      // here would vanish silently: composer cleared, no bubble.
      try {
        final String sentMid;
        if (widget.isDm) {
          sentMid = await ref.read(chatProvider.notifier).sendMessage(
                widget.peerId!,
                text,
                replyToMid: replyMid,
                linkPreview: preview,
              );
        } else {
          sentMid = await ref.read(channelChatProvider.notifier).sendMessage(
                widget.serverId!,
                widget.channelId!,
                text,
                replyToMid: replyMid,
                linkPreview: preview,
              );
        }
        if (pendingUrl != null) {
          _latePreview.arm(pendingUrl, sentMid);
          // Nothing is in flight when the debounce never fired.
          if (!wasLoading) _fetchPreview(pendingUrl);
        }
      } catch (e) {
        if (!mounted || _routeDeactivated) return;
        if (restoreFailedDraft(_controller, text)) {
          if (_replyToMessageId == null) {
            setState(() {
              _replyToMessageId = replyMid;
              _replyToText = replyText;
              _replyToSenderName = replySender;
            });
          }
          _urlDebounce?.cancel();
          _detectUrl();
        }
        // Mute, slow mode and missing permission each carry their own sentence.
        HollowToast.show(
            context, friendlyError(e, fallback: kSendFailedFallback),
            type: HollowToastType.error);
        return;
      }
    }
    // Instant, not animated: the sender is already at the bottom, and animating
    // races the auto-scroll and the input bar collapsing after clear(), which
    // is the iOS "jump for a second" after sending.
    _jumpToBottom();
    _markSeen(late: false);
  }

  /// Media-only channel gate: false, and toasts, unless the staged send is an
  /// accepted image, GIF or video.
  bool _passesMediaOnlyGate(List<StagedAttachment> staged) {
    if (!_channelMediaOnly) return true;
    if (staged.isEmpty) {
      HollowToast.show(
        context,
        'This is a media-only channel. Attach an image, GIF, or video',
        type: HollowToastType.info,
      );
      return false;
    }
    if (staged.any((a) => !kMediaOnlyExtensions.contains(a.ext))) {
      HollowToast.show(
        context,
        'This is a media-only channel. Only images, GIFs, and videos can be posted',
        type: HollowToastType.info,
      );
      return false;
    }
    return true;
  }

  /// Reset reply/staged-file/staged-link/mention state after a send.
  void _clearComposerState() {
    setState(() {
      _replyToMessageId = null;
      _replyToText = null;
      _replyToSenderName = null;
      _staged = const [];
      _stagedPreviewUrl = null;
      _stagedPreview = null;
      _stagedPreviewLoading = false;
      _stagedHollowLink = null;
      _mentionCandidates = [];
      _mentionAtPosition = -1;
    });
  }

  /// The optimistic insert and send pipeline shared by staged files, voice
  /// messages and shared packs: one file message, or an album for two or more.
  /// Every insert comes BEFORE its network send so the bubble renders from the
  /// local path; the sender's FileCompleted reload then replaces it, and dedup
  /// by message_id prevents a second bubble. True when every item went out and
  /// the node has read it, so a temp file behind one may be deleted.
  Future<bool> _sendFiles(
    List<StagedAttachment> items, {
    required String caption,
    required String errorToast,
  }) async {
    // The full pipeline rather than raw sendFile: transfer progress, video
    // thumbnail pre-extraction and the size refusal.
    final members = widget.isDm
        ? null
        : ref.read(serverMembersProvider(widget.serverId!)).valueOrNull;
    var unread = 0;
    final readItems = <StagedAttachment>[];
    final outcome = await sendStagedAttachments(
      items: items,
      caption: caption,
      mintId: () => widget.isDm
          ? ref.read(networkServiceProvider).mintDmMessageId(widget.peerId!)
          : ref
              .read(networkServiceProvider)
              .mintChannelMessageId(widget.serverId!, widget.channelId!),
      addOptimistic: (item, messageId, text, albumId) {
        if (widget.isDm) {
          ref.read(chatProvider.notifier).addFileMessage(
                widget.peerId!,
                messageId,
                item.name,
                item.sizeBytes,
                item.ext,
                item.isImage,
                item.path,
                text: text,
                albumId: albumId,
              );
        } else {
          ref.read(channelChatProvider.notifier).addFileMessage(
                widget.serverId!,
                widget.channelId!,
                messageId,
                item.name,
                item.sizeBytes,
                item.ext,
                item.isImage,
                item.path,
                text: text,
                albumId: albumId,
              );
        }
        _jumpToBottom();
      },
      send: (item, messageId, text, albumId) async {
        if (item.viaNode && item.picked) {
          await PickedCopies.noteLargeSend(messageId, item.path);
        }
        final read = await ref.read(fileTransferProvider.notifier).sendFile(
                peerId: widget.isDm ? widget.peerId : null,
                serverId: widget.isDm ? null : widget.serverId,
                channelId: widget.isDm ? null : widget.channelId,
                filePath: item.path,
                messageId: messageId,
                messageText: text,
                memberCount: members?.length ?? 0,
                // The display name is the voice-recorder signal; the wire carries
                // a dedicated flag (auto-download gate exemption, issue #41).
                isVoice: item.name == _kVoiceMessageName,
                album: albumId,
                viaNode: item.viaNode,
                name: item.name,
                isImage: item.isImage,
              );
        if (!read) unread++;
        if (read) readItems.add(item);
      },
    );
    // The node holds its own copy now; the bubble already points at it.
    unawaited(forgetPickedCopies(readItems));
    if (outcome.failed > 0 && mounted && !_routeDeactivated) {
      final cause = outcome.firstError;
      HollowToast.show(context,
          cause == null ? errorToast : friendlyError(cause, fallback: errorToast),
          type: HollowToastType.error);
    }    return outcome.failed == 0 && unread == 0;
  }

  Future<void> _pickFile({bool photosAndVideos = false}) async {
    final filter = phonePickFilter(defaultTargetPlatform,
        photosAndVideos: photosAndVideos, mediaOnly: _channelMediaOnly);
    final room = kMaxAlbumItems - _staged.length;
    var incoming = const <StagedAttachment>[];
    var failed = 0;
    try {
      incoming = filter == null
          ? await _pickFromMediaPicker(room, onFailed: (n) => failed = n)
          : await _pickFromPlugin(filter);
    } on PlatformException catch (e) {
      // `busy`: a picker is already open, and its answer stages the pick.
      if (e.code == 'busy') return;
      if (e.code == 'no_picker') {
        incoming = await _pickFromPlugin(
            (type: FileType.media, extensions: null)).catchError((_) =>
            const <StagedAttachment>[]);
      } else if (mounted) {
        HollowToast.show(context, "Couldn't open your photos and videos. Try again.",
            type: HollowToastType.error);
      }
    }
    if (failed > 0 && mounted) {
      HollowToast.show(context, pickFailedNotice(failed),
          type: HollowToastType.error);
    }
    await _stageIncoming(incoming);
  }

  Future<void> _stageIncoming(List<StagedAttachment> incoming) async {
    if (incoming.isEmpty) return;
    if (!mounted) {
      unawaited(forgetPickedCopies(incoming));
      return;
    }

    // STAGED rather than auto-sent, so a caption can be added and more files
    // joined into an album; a file over the send limit is left out with a
    // notice. The re-focus waits for the OS to return window
    // focus from the file dialog, which a synchronous requestFocus would race.
    final accepted = await admitStagedAttachments(
      context,
      current: _staged,
      incoming: incoming,
      mediaOnly: _channelMediaOnly,
      dmPeerId: widget.isDm ? widget.peerId : null,
      friendName: widget.isDm && widget.peerId != null
          ? displayNameFor(ref.read(profileProvider), widget.peerId!)
          : '',
      offerNode: widget.isDm && widget.peerId != null
          ? offerNodeFrom(ref, widget.peerId!)
          : null,
      openNodeSetting: widget.isDm && widget.peerId != null
          ? openNodeSettingFrom(ref, widget.peerId!, phone: true)
          : null,
    );
    final staged = mounted ? appendStaged(_staged, accepted) : _staged;
    unawaited(forgetPickedCopies(incoming, kept: staged));
    if (!mounted || accepted.isEmpty) return;
    setState(() => _staged = staged);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _focusNode.requestFocus();
    });
  }
  /// Android's photo picker, for at most [room] more items; an album with no
  /// room left says so without opening it.
  Future<List<StagedAttachment>> _pickFromMediaPicker(int room,
      {void Function(int failed)? onFailed}) async {
    if (room <= 0) {
      if (mounted) {
        HollowToast.show(
            context, 'You can attach up to $kMaxAlbumItems files at a time',
            type: HollowToastType.info);
      }
      return const [];
    }
    final picked = await pickPhotosAndVideos(
        maxItems: room,
        maxBytes: widget.isDm
            ? ref.read(dmPickMaxBytesProvider(
                ref.read(deviceLinkProvider).identityOf(widget.peerId!)))
            : kMaxFileSendBytes);
    if (picked == null) return const [];
    if (picked.failed.isNotEmpty) onFailed?.call(picked.failed.length);
    return picked.picks;
  }

  Future<List<StagedAttachment>> _pickFromPlugin(
      ({FileType type, List<String>? extensions}) filter) async {
    final result = await PickedCopies.pickFiles(
      type: filter.type,
      allowedExtensions: filter.extensions,
      allowMultiple: true,
    );
    return [
      for (final f in result?.files ?? const <PlatformFile>[])
        if (f.path != null)
          StagedAttachment(
              path: f.path!, name: f.name, sizeBytes: f.size, picked: true),
    ];
  }

  /// The emoji, GIF and sticker picker as a tall sheet over the chat. Like the
  /// desktop popover, an emoji goes into the text and closes it, and a GIF or
  /// sticker sends (issue #36) and closes it.
  Future<void> _openExpressions() async {
    final hadKeyboard = _focusNode.hasFocus;
    _focusNode.unfocus();
    var picked = false;
    await showHollowSheet<void>(
      context: context,
      scrollControlled: true,
      maxHeightFactor: kSheetTallHeightFactor,
      builder: (sheetContext) {
        void close() {
          picked = true;
          Navigator.of(sheetContext).pop();
        }

        final media = MediaQuery.of(sheetContext);
        return SizedBox(
          height: media.size.height * kSheetTallHeightFactor,
          child: Padding(
            // The panel's own search raises the keyboard over the sheet.
            padding: EdgeInsets.only(
                bottom: media.viewInsets.bottom + media.padding.bottom),
            child: ExpressionPanel(
              // Null in a DM or a conference: the rating clamp, the Server
              // tabs and server emotes only apply to real servers.
              serverId: _isConference ? null : widget.serverId,
              assets: true,
              // Emote tokens become 1-char placeholders rendered inline as the
              // image.
              onEmoji: (emoji) {
                close();
                _insertAtCursor(_controller.displayTextFor(emoji));
              },
              onAsset: (token) {
                close();
                _sendAsset(token);
              },
              onSharePack: (path, name) async {
                close();
                await _shareFileToChat(path, name);
              },
              // The page goes over the chat, so back returns to it.
              onManage: (target) {
                close();
                openExpressionManagePhone(context, ref, target,
                    _isConference ? null : widget.serverId);
              },
            ),
          ),
        );
      },
    );
    // Closed without a pick: the keyboard comes back only if it was up.
    if (mounted && !picked && hadKeyboard) _focusNode.requestFocus();
  }

  /// A tap on the conversation puts the keyboard away, from whichever of the
  /// page's fields raised it.
  void _dismissKeyboard() {
    _focusNode.unfocus();
    _editFocusNode.unfocus();
    _searchFocusNode.unfocus();
  }

  /// A finger pulling the list back through older messages is done typing
  /// (iOS onDrag). Toward the newest it is heading back to the composer, and
  /// at the bottom that drag is only the overscroll, so the keyboard stays.
  void _dismissOnDragToOlder(ScrollNotification n) {
    if (n is! ScrollUpdateNotification || n.dragDetails == null) return;
    if (n.depth != 0 || n.metrics.axis != Axis.vertical) return;
    // Reversed list: older is the growing offset.
    if ((n.scrollDelta ?? 0) > 0) _dismissKeyboard();
  }

  /// Inserts [text] at the composer's cursor, replacing any selection.
  void _insertAtCursor(String text, {bool refocus = true}) {
    final sel = _controller.selection;
    final base = sel.isValid ? sel.baseOffset : _controller.text.length;
    final newText = _controller.text.replaceRange(
      base.clamp(0, _controller.text.length),
      (sel.isValid ? sel.extentOffset : base).clamp(0, _controller.text.length),
      text,
    );
    _controller.text = newText;
    _controller.selection = TextSelection.collapsed(offset: base + text.length);
    if (refocus) _focusNode.requestFocus();
  }

  /// Send-on-click (issue #36). No keyboard afterwards: the sent GIF or
  /// sticker is what the person wants to see.
  Future<void> _sendAsset(String token) async {
    _insertAtCursor(_controller.displayTextFor(token), refocus: false);
    await _handleSend(refocus: false);
  }

  /// Sends an already-written file straight into this conversation with no save
  /// dialog, the "Share pack to this chat" path (issue #36).
  ///
  /// The file is NOT deleted afterwards: our own bubble keeps pointing at it,
  /// so it lives out its life in the temp directory the OS sweeps.
  Future<void> _shareFileToChat(String path, String fileName) async {
    if (!mounted) return;
    await _sendFiles([StagedAttachment.fromPath(path, name: fileName)],
        caption: '', errorToast: "The pack didn't send. Try again.");
  }
  void _showAttachSheet() {
    final hollow = HollowTheme.of(context);
    Widget row(IconData icon, String label, VoidCallback onTap) {
      return HollowListRow(
        touch: true,
        title: label,
        leading: Icon(icon, size: 20, color: hollow.textSecondary),
        onTap: () {
          Navigator.pop(context);
          onTap();
        },
      );
    }

    showHollowSheet<void>(
      context: context,
      builder: (_) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            row(LucideIcons.image, 'Photo or video',
                () => _pickFile(photosAndVideos: true)),
            row(LucideIcons.paperclip, 'File', _pickFile),
            const SizedBox(height: HollowSpacing.sm),
          ],
        ),
      ),
    );
  }

  Future<void> _stageVoiceMessage(VoiceRecordingResult result) async {
    setState(() => _isRecordingVoice = false);
    final file = File(result.filePath);
    if (!await file.exists()) return;
    final size = await file.length();
    if (fileTooLargeToSend(size)) {
      try { await file.delete(); } catch (_) {}
      if (mounted) {
        HollowToast.show(context, kVoiceMessageTooLargeNotice,
            type: HollowToastType.info);
      }
      return;
    }
    // Optimistic insert first, so the FileCompleted reload repoints diskPath to
    // the files/ copy before the temp file below is deleted.
    final read = await _sendFiles([
      StagedAttachment(
          path: result.filePath, name: _kVoiceMessageName, sizeBytes: size),
    ], caption: '', errorToast: "Your voice message didn't send. Try again.");
    // Only once the node has read it: a recording deleted first never sends
    // (#181).
    if (read) {
      try { await file.delete(); } catch (_) {}
    }
  }

  void _setReply(String messageId, String senderName, String text) {
    setState(() {
      _replyToMessageId = messageId;
      _replyToSenderName = senderName;
      _replyToText = text;
    });
    _focusNode.requestFocus();
  }

  void _detectUrl() {
    if (!mounted) return;
    // Previews off: never touch the pasted URL at all (issue #45).
    if (!ref.read(linkPreviewsEnabledProvider)) return;
    final text = _controller.text;
    final match = _urlRegex.firstMatch(text);
    final url = match?.group(0);
    if (url == _stagedPreviewUrl) return;
    if (url == null) {
      setState(() {
        _stagedPreviewUrl = null;
        _stagedPreview = null;
        _stagedPreviewLoading = false;
        _stagedHollowLink = null;
      });
      return;
    }

    final hollowLinks = extractHollowLinks(url);
    if (hollowLinks.isNotEmpty) {
      setState(() {
        _stagedPreviewUrl = url;
        _stagedPreview = null;
        _stagedPreviewLoading = false;
        _stagedHollowLink = hollowLinks.first;
      });
      return;
    }

    setState(() {
      _stagedPreviewUrl = url;
      _stagedPreview = null;
      _stagedPreviewLoading = true;
      _stagedHollowLink = null;
    });
    _fetchPreview(url);
  }

  Future<void> _fetchPreview(String url) async {
    try {
      final preview = await network_api.fetchLinkPreview(url: url);
      if (!mounted) return;
      // The send raced this fetch, so the card lands on the message that
      // already went out (issue #45).
      final lateMid = _latePreview.claim(url);
      if (lateMid != null) _attachPreview(lateMid, preview);
      if (_stagedPreviewUrl != url) return;
      setState(() {
        _stagedPreview = preview;
        _stagedPreviewLoading = false;
      });
    } catch (_) {
      if (!mounted) return;
      _latePreview.claim(url);
      if (_stagedPreviewUrl != url) return;
      setState(() {
        _stagedPreviewUrl = null;
        _stagedPreview = null;
        _stagedPreviewLoading = false;
      });
    }
  }

  /// Lands a card on an already-sent message. Quiet on failure: the send already
  /// succeeded on screen and a missing card is cosmetic.
  void _attachPreview(String messageId, network_api.LinkPreviewRef? preview) {
    final future = widget.isDm
        ? ref
            .read(chatProvider.notifier)
            .attachLinkPreview(widget.peerId!, messageId, preview)
        : ref.read(channelChatProvider.notifier).attachLinkPreview(
            widget.serverId!, widget.channelId!, messageId, preview);
    future.catchError((Object e) {
      debugPrint('[HOLLOW] Late link preview attach failed: $e');
    });
  }

  /// Keeps the card honest after an edit (issue #45), like the desktop twin.
  Future<void> _resyncPreviewAfterEdit(String messageId, String newText) async {
    if (!ref.read(linkPreviewsEnabledProvider)) return;
    final String? oldUrl;
    if (widget.isDm) {
      final msgs = ref.read(chatProvider)[widget.peerId!] ?? const [];
      final idx = msgs.indexWhere((m) => m.messageId == messageId);
      oldUrl = idx == -1 ? null : msgs[idx].linkPreview?.url;
    } else {
      final key = '${widget.serverId}:${widget.channelId}';
      final msgs = ref.read(channelChatProvider)[key] ?? const [];
      final idx = msgs.indexWhere((m) => m.messageId == messageId);
      oldUrl = idx == -1 ? null : msgs[idx].linkPreview?.url;
    }
    final newUrl = _urlRegex.firstMatch(newText)?.group(0);

    if (newUrl == oldUrl) return;
    if (newUrl == null) {
      _attachPreview(messageId, null);
      return;
    }
    if (extractHollowLinks(newUrl).isNotEmpty) {
      if (oldUrl != null) _attachPreview(messageId, null);
      return;
    }
    try {
      final preview = await network_api.fetchLinkPreview(url: newUrl);
      if (!mounted || _routeDeactivated) return;
      _attachPreview(messageId, preview);
    } catch (_) {
      // Leave the existing card rather than blanking it on a transient failure.
    }
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final bg = ref.watch(backgroundProvider);
    _registerBuildListeners();
    // A voice room with its text chat off (#107) shows none of its history.
    final chatClosed = !widget.isDm &&
        !ref.watch(channelChatOpenProvider(
            (serverId: widget.serverId!, channelId: widget.channelId!)));

    Widget scaffold = Scaffold(
      backgroundColor:
          bg.hasBackground ? Colors.transparent : hollow.background,
      // The spacer under the composer makes room for the keyboard itself, in
      // the composer's colour down to the screen's edge.
      resizeToAvoidBottomInset: false,
      // Custom-emote pull source for every token and reaction: a DM asks the
      // counterpart's devices, a channel asks a room member.
      body: EmoteScope(
        serverId: widget.serverId,
        peerHint: widget.peerId,
        child: _UnderStatusBar(
          child: Column(
            children: [
              _buildHeader(),
              // Pinned above the message list so the warning survives
              // scrollback and restarts, and self-hiding when clear.
              if (widget.isDm) SecurityAlertBanner(peerId: widget.peerId!),
              if (widget.isDm)
                NodeForeignOfferNotice(peerId: widget.peerId!, touch: true),
              if (widget.isDm)
                IdentityDestroyedBanner(peerId: widget.peerId!),
              // The call you are in, from any chat: tap it to open the call.
              const MobileMinimisedCall(),
              if (widget.isDm && !_watchDmPeerBlocked())
                MobileCallElsewhereBar(
                    peerMaster: ref
                        .watch(deviceLinkProvider)
                        .identityOf(widget.peerId!)),
              // Searching would bring a blocked person's messages back.
              // Its own context: the header's see-through chrome over a
              // wallpaper, not the route's opaque theme.
              if (_searchOpen && !_watchDmPeerBlocked())
                HollowPageSwipeExclusion(
                  child: Builder(
                      builder: (context) =>
                          _buildSearchBar(HollowTheme.of(context))),
                ),
              if (!widget.isDm) _buildSyncIndicator(hollow),
              if (widget.isDm) _buildDmOlderIndicator(hollow),
              if (!widget.isDm && !_isConference)
                ServerRecoveryNotices(serverId: widget.serverId!, touch: true),
              if (chatClosed)
                const Expanded(
                  child: HollowEmptyState(
                      title: 'Text chat is off in this voice room'),
                )
              else if (!widget.isDm && !_canReadChannel)
                _buildNoReadPermission(hollow)
              else
                _buildMessageArea(),
              // Just above the input cluster, where the thumb already rests.
              const SystemStatusBanner(anchor: StatusBannerAnchor.bottom),
              const ClockSkewBanner(anchor: StatusBannerAnchor.bottom),
              HollowPageSwipeExclusion(
                child: _TypingBar(
                  contextKey: widget.isDm ? widget.peerId! : _channelKey,
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      if (_mentionCandidates.isNotEmpty) _buildMentionPanel(hollow),
                      if (_emoteCandidates.isNotEmpty) _buildEmotePanel(hollow),
                      if (_replyToMessageId != null)
                        ChatReplyPreviewBar(
                          senderName: _replyToSenderName ?? '',
                          text: _replyToText ?? '',
                          imagePath: null,
                          onCancel: _cancelReply,
                        ),
                      StagedLinkArea(
                        hollowLink: _stagedHollowLink,
                        previewUrl: _stagedPreviewUrl,
                        preview: _stagedPreview,
                        previewLoading: _stagedPreviewLoading,
                        onDismissHollowLink: _dismissStagedHollowLink,
                        onDismissPreview: _dismissStagedPreview,
                      ),
                      if (_staged.isNotEmpty)
                        StagedAttachmentStrip(
                          items: _staged,
                          onRemove: (i) {
                            final gone = _staged[i];
                            setState(() => _staged = [..._staged]..removeAt(i));
                            unawaited(forgetPickedCopies([gone], kept: _staged));
                          },
                          onReorder: (from, to) => setState(
                              () => _staged = reorderStaged(_staged, from, to)),
                        ),
                      if (!widget.isDm && _slowModeReadyAt != null)
                        _buildSlowModeNotice(hollow),
                      _buildComposerOrBanner(hollow),
                      const MobileKeyboardSpacer(),
                    ],
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );

    scaffold = WallpaperBackdrop(child: scaffold);

    // A server's channel: a drag anywhere toward the reading end goes back to
    // the channel list, the other way pulls the members in.
    scaffold = HollowPageSwipe(
      back: _listedServerId != null,
      onSwipeLeft: _hasMemberPanel ? _dragMembersIn : null,
      child: scaffold,
    );

    return LeaveWithServer(
      serverId: _listedServerId,
      child: Stack(
        children: [
          scaffold,
          if (_hasMemberPanel)
            Positioned.fill(
              child: MobileMemberSidePanel(
                  key: _memberPanel, serverId: widget.serverId!),
            ),
          // For messages arriving in OTHER conversations, above the members
          // panel too. Offset below the status bar and chat header so it
          // cannot cover the header controls.
          MobileInChatBanner(
            currentPeerId: widget.peerId,
            currentServerId: widget.serverId,
            currentChannelId: widget.channelId,
            topOffset: MediaQuery.paddingOf(context).top + 64,
          ),
        ],
      ),
    );
  }

  final _memberPanel = GlobalKey<MobileMemberSidePanelState>();

  /// A server that no longer counts us shows no members.
  bool get _hasMemberPanel =>
      !widget.isDm &&
      widget.serverId != null &&
      !ref.watch(serverChannelsWithheldProvider(widget.serverId!));

  HollowSwipeDrive? _dragMembersIn() {
    _dismissKeyboard();
    return _memberPanel.currentState?.startDrag();
  }

  void _openMembers() {
    _dismissKeyboard();
    _memberPanel.currentState?.open();
  }

  /// ref.listen registrations, called unconditionally from build(), which is all
  /// Riverpod requires. The message-list growth listeners stay inside the list
  /// builders so they register only while a list actually shows.
  void _registerBuildListeners() {
    // Back from the background at the bottom of the chat: what came in while
    // away is read now.
    ref.listen<AppLifecycleState>(appLifecycleProvider, _onLifecycleChanged);
    // The channel being viewed can stop being visible in real time (tier raised,
    // or a demotion); the CRDT already propagated, so this only pops the route.
    if (!widget.isDm && widget.serverId != null && widget.channelId != null) {
      ref.listen(visibleChannelsProvider, _onVisibleChannelsChanged);
      // Files pushed while this channel was off screen (app away, locked, or
      // another route on top) kept only their card: pull the ones in view.
      ref.listen<bool>(
          channelsOnScreenProvider.select((s) => s.contains(
              (serverId: widget.serverId!, channelId: widget.channelId!))),
          (prev, shown) {
        if (shown && prev != true) _fileSweep?.onMoved();
      });
    }
  }

  /// The files of the channel rows on screen, as on desktop; none for a DM or a meeting.
  late final _fileSweep = widget.isDm || _isConference
      ? null
      : ViewportFileSweep(
          positions: _positionsListener,
          rows: () {
            if (!mounted || _routeDeactivated) return null;
            final display = _displayMessages(
                ref.read(channelChatProvider)[_channelKey] ??
                    const <ChannelChatMessage>[]);
            return (display: display, albums: _channelAlbums);
          },
          sweep: (display, albums, first, last) => ref
              .read(channelChatProvider.notifier)
              .requestVisibleFiles(
                  widget.serverId!, widget.channelId!, display, first, last,
                  albums: albums),
        );

  /// The server whose leaving the list closes this page. A meeting is never in
  /// the server list.
  String? get _listedServerId {
    final sid = widget.serverId;
    if (widget.isDm || sid == null || widget.channelId == null) return null;
    return sid.startsWith('conf:') ? null : sid;
  }

  void _onLifecycleChanged(AppLifecycleState? prev, AppLifecycleState next) {
    if (!mounted || _routeDeactivated) return;
    if (next.isBackground || !(prev?.isBackground ?? false)) return;
    if (_isInAutoScrollZone && _frozenLen == null) _markSeen(late: false);
  }

  void _onVisibleChannelsChanged(
      Map<String, ChannelInfo>? prev, Map<String, ChannelInfo> next) {
    // A popped route's listener still fires during the pop frame, where ref.read
    // on the deactivated element crashes.
    if (!mounted || _routeDeactivated) return;
    // visibleChannels tracks the SELECTED server, so any other one is not about
    // this route.
    if (ref.read(selectedServerProvider) != widget.serverId) return;
    if (next.containsKey(widget.channelId)) return;
    final gate = ref.read(ageGateProvider);
    final now = ref.read(channelListProvider)[widget.channelId];
    // Off the lists only until the relay has told this phone what our computers
    // said meanwhile: a page stays, as a server's does.
    if (now != null && gate.withHeld(false).showsChannel(now)) return;
    sayChannelHidden(ref.read, before: prev?[widget.channelId], now: now);
    WidgetsBinding.instance.addPostFrameCallback((_) => _closeHidden());
  }

  /// Leaves the stack wherever this route sits in it: the label that opened the
  /// channel may be switched off on a page above it, which stays.
  void _closeHidden() {
    if (!mounted || _routeDeactivated) return;
    final route = ModalRoute.of(context);
    if (route == null || !route.isActive || route.isFirst) return;
    if (route.isCurrent) {
      Navigator.of(context).pop();
    } else {
      Navigator.of(context).removeRoute(route);
    }
  }

  /// Whether this channel grants us Permission.readMessages.
  bool get _canReadChannel =>
      (ref.watch(myPermissionsProvider(widget.serverId!)).valueOrNull ??
              Permission.all) &
          Permission.readMessages !=
      0;

  Widget _buildHeader() {
    return _MobileChatHeader(
      peerId: widget.peerId,
      serverId: widget.serverId,
      channelId: widget.channelId,
      channelName: widget.channelName,
      searchOpen: _searchOpen,
      onSearchToggle: _toggleSearch,
      onJumpToMessage: _jumpToMessageId,
      onMembers: _hasMemberPanel ? _openMembers : null,
      backToChannels: _listedServerId != null,
    );
  }

  void _toggleSearch() {
    setState(() {
      _searchOpen = !_searchOpen;
      if (!_searchOpen) _clearSearch();
    });
    if (_searchOpen) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        _searchFocusNode.requestFocus();
      });
    }
  }

  Widget _buildNoReadPermission(HollowTheme hollow) {
    return const Expanded(
      child: HollowEmptyState(
        glyph: LucideIcons.eyeOff,
        title: 'You don\'t have permission to read messages in this channel',
      ),
    );
  }

  Widget _buildMessageArea() {
    return Expanded(
      child: MediaViewerScope(
        mediaContext: widget.isDm
            ? MediaContext(contextType: 'dm', contextId: widget.peerId ?? '')
            : MediaContext(contextType: 'channel', contextId: _channelKey),
        actions: _mediaActions(),
        // The whole area, empty space included, so a tap anywhere on the
        // conversation counts; rows that take taps still win first. The drag
        // only arrives when the list does not take it (a chat too short to
        // scroll): the same pull down as `_dismissOnDragToOlder`.
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: _dismissKeyboard,
          onVerticalDragUpdate: (d) {
            if (d.delta.dy > 0) _dismissKeyboard();
          },
          child: SizedBox.expand(
            child: Stack(
              children: [
                widget.isDm ? _buildDmMessages() : _buildChannelMessages(),
                _buildUnreadPillOverlay(),
              ],
            ),
          ),
        ),
      ),
    );
  }

  /// What the media viewer may do to a message of this conversation.
  MediaViewerActions _mediaActions() => MediaViewerActions(
        onReply: _setReplyTo,
        onJumpTo: _jumpToMessageId,
        onDelete: _deleteMessage,
        onReact: (messageId, emoji) async {
          if (widget.isDm) {
            final msg = _dmMessageById(messageId);
            if (msg != null) await _toggleDmReaction(msg, emoji);
            return;
          }
          final msg = _channelMessageById(messageId);
          if (msg != null) await _toggleChannelReaction(msg, emoji);
        },
        onSaveAs: (a) => saveFromViewer(context, ref, a),
      );

  ChatMessage? _dmMessageById(String messageId) {
    for (final m in ref.read(chatProvider)[widget.peerId ?? ''] ?? const []) {
      if (m.messageId == messageId) return m;
    }
    return null;
  }

  ChannelChatMessage? _channelMessageById(String messageId) {
    for (final m in ref.read(channelChatProvider)[_channelKey] ?? const []) {
      if (m.messageId == messageId) return m;
    }
    return null;
  }

  void _setReplyTo(String messageId) {
    if (_notSent(messageId)) return;
    final profiles = ref.read(profileProvider);
    if (widget.isDm) {
      final msg = _dmMessageById(messageId);
      if (msg == null) return;
      final sender = msg.isMe
          ? (ref.read(identityProvider).peerId ?? '')
          : (widget.peerId ?? '');
      _setReply(messageId, displayNameFor(profiles, sender),
          _attachmentPreviewText(msg.fileAttachment, msg.text));
      return;
    }
    final msg = _channelMessageById(messageId);
    if (msg == null) return;
    final master = ref.read(deviceLinkProvider).identityOf(msg.senderId);
    _setReply(messageId, displayNameFor(profiles, master),
        _attachmentPreviewText(msg.fileAttachment, msg.text));
  }

  void _jumpToMessageId(String messageId, {bool far = true}) {
    final ids = widget.isDm
        ? [
            for (final m in _displayMessages(
                ref.read(chatProvider)[widget.peerId ?? ''] ??
                    const <ChatMessage>[]))
              m.messageId,
          ]
        : [
            for (final m in _displayMessages(
                ref.read(channelChatProvider)[_channelKey] ??
                    const <ChannelChatMessage>[]))
              m.messageId,
          ];
    final index = ids.indexOf(_albumAnchors[messageId] ?? messageId);
    if (index != -1) {
      _scrollToMessage(index);
    } else if (far && !widget.isDm) {
      _jumpFar(messageId);
    }
  }

  /// A channel row this device keeps but the route does not hold: move the window to
  /// it, then scroll there once it is drawn.
  Future<void> _jumpFar(String messageId) async {
    final moved = await ref
        .read(channelChatProvider.notifier)
        .jumpTo(widget.serverId!, widget.channelId!, messageId);
    if (!moved || !mounted) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _jumpToMessageId(messageId, far: false);
    });
  }

  Widget _buildUnreadPillOverlay() { // design-ignore: places the unread jump pill, not a label
    final unreadCount = widget.isDm
        ? ref.watch(unreadProvider
            .select((s) => s.dmUnreadCounts[widget.peerId!] ?? 0))
        : ref.watch(unreadProvider
            .select((s) => s.channelUnreadCounts[_channelKey] ?? 0));
    return Positioned(
      bottom: HollowSpacing.md,
      left: 0,
      right: 0,
      child: Center(
        child: UnreadJumpFade(
          // A window far back holds what arrives apart from its rows.
          count: _isInAutoScrollZone
              ? 0
              : _window.detached
                  ? unreadCount
                  : unreadBelow(unreadCount,
                      rows: _conversationLength(), frozen: _frozenLen),
          onTap: _scrollToBottom,
        ),
      ),
    );
  }

  void _cancelReply() {
    setState(() {
      _replyToMessageId = null;
      _replyToText = null;
      _replyToSenderName = null;
    });
  }

  void _dismissStagedHollowLink() {
    _urlDebounce?.cancel();
    setState(() {
      _stagedPreviewUrl = null;
      _stagedHollowLink = null;
    });
  }

  void _dismissStagedPreview() {
    _urlDebounce?.cancel();
    setState(() {
      _stagedPreviewUrl = null;
      _stagedPreview = null;
      _stagedPreviewLoading = false;
    });
  }

  /// Slow-mode countdown pill.
  Widget _buildSlowModeNotice(HollowTheme hollow) {
    final secs =
        (_slowModeReadyAt!.difference(DateTime.now()).inSeconds + 1).clamp(1, 3600);
    return Container(
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.md,
        vertical: HollowSpacing.xs,
      ),
      color: hollow.surface,
      child: HollowBadge('Slow mode, ${secs}s',
          kind: HollowBadgeKind.warning, icon: LucideIcons.timer),
    );
  }

  /// The input bar, or the explanatory banner where posting is blocked.
  Widget _buildComposerOrBanner(HollowTheme hollow) {
    if (_watchDmPeerBlocked()) return const SizedBox.shrink();
    if (!widget.isDm) {
      final canPost = ref.watch(canPostInChannelProvider((
        serverId: widget.serverId!,
        channelId: widget.channelId!,
      )));
      // Keeps the grant-expiry timer alive while this channel is open: a lapsed
      // temporary grant emits no network event.
      ref.watch(myChannelGrantProvider((
        serverId: widget.serverId!,
        channelId: widget.channelId!,
      )));
      final muteText = muteBannerText(
          ref.watch(myMuteStatusProvider(widget.serverId!)).valueOrNull);
      final removed = _isConference
          ? null
          : recoveryComposerBlock(ref, widget.serverId!);
      final chatOpen = ref.watch(channelChatOpenProvider((
        serverId: widget.serverId!,
        channelId: widget.channelId!,
      )));
      // The message area says why (#107); nothing to type into.
      if (!chatOpen) return const SizedBox.shrink();
      if (ref.watch(serverRelayDeniedProvider(widget.serverId!))) {
        return SafeArea(
          top: false,
          child: RelayDeniedNotice(
              serverId: widget.serverId!, meeting: _isConference, touch: true),
        );
      }
      final elsewhere = ref.watch(serverElsewhereProvider(widget.serverId!));
      if (elsewhere != null) {
        return SafeArea(
          top: false,
          child: RelayElsewhereNotice(
              serverId: widget.serverId!,
              relay: elsewhere.relay,
              owned: elsewhere.owned,
              touch: true),
        );
      }
      if (!canPost || muteText != null || removed != null) {
        return _buildBlockedBanner(hollow, removed ?? muteText);
      }
    }
    return _buildInputArea();
  }

  Widget _buildBlockedBanner(HollowTheme hollow, String? reason) {
    return Container(
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.md,
        vertical: HollowSpacing.lg,
      ),
      decoration: BoxDecoration(
        color: hollow.surface,
        border: Border(top: BorderSide(color: hollow.border)),
      ),
      child: Center(
        child: Text(
          reason ??
              'You don\'t have permission to send messages in this channel',
          textAlign: TextAlign.center,
          style: HollowTypography.bodySmall.copyWith(color: hollow.textSecondary),
        ),
      ),
    );
  }

  Widget _buildInputArea() {
    // The recorder sits in the composer's own bar, as on desktop.
    if (_isRecordingVoice) {
      return chatInputBarShell(
        HollowTheme.of(context),
        flushTop: _replyToMessageId != null || _staged.isNotEmpty,
        child: VoiceRecorderBar(
          onFinished: _stageVoiceMessage,
          onCancelled: () => setState(() => _isRecordingVoice = false),
        ),
      );
    }
    return chatInputBarShell(
      HollowTheme.of(context),
      flushTop: _replyToMessageId != null || _staged.isNotEmpty,
      child: ChatComposerRow(
        controller: _controller,
        focusNode: _focusNode,
        layerLink: _composerLink,
        hintText: _composerHint(),
        onChanged: _onTextChanged,
        // A phone keyboard's return adds a line; Send is the button.
        onKey: (_) => KeyEventResult.ignored,
        onAttach: _showAttachSheet,
        onRecord: _startVoiceRecording,
        onExpressions: (_) => _openExpressions(),
        onSend: _handleSend,
        hasStaged: _staged.isNotEmpty,
        autofocus: false,
        onPasteFiles: _stagePastedFiles,
      ),
    );
  }

  /// A menu Paste of an image or copied files stages them like a pick.
  void _stagePastedFiles(List<PastedFile> files) {
    unawaited(_stageIncoming([
      for (final f in files)
        StagedAttachment(path: f.path, name: f.name, sizeBytes: f.size),
    ]));
  }

  String _composerHint() {
    if (!widget.isDm) return 'Message #${widget.channelName ?? 'channel'}';
    final savedId = ref.watch(savedMessagesPeerIdProvider);
    if (savedId != null &&
        ref.watch(deviceLinkProvider).identityOf(widget.peerId!) == savedId) {
      return 'Note to self';
    }
    return 'Message ${displayNameFor(ref.watch(profileProvider), widget.peerId!)}';
  }

  void _startVoiceRecording() {
    // A voice note is audio, not media, so a media-only channel refuses it
    // before recording rather than after.
    if (_channelMediaOnly) {
      HollowToast.show(
        context,
        'This is a media-only channel. Voice messages can\'t be posted here',
        type: HollowToastType.info,
      );
      return;
    }
    setState(() => _isRecordingVoice = true);
  }

  bool _retryingSync = false;

  Future<void> _retrySync() async {
    setState(() => _retryingSync = true);
    try {
      await network_api.requestChannelSync(
        serverId: widget.serverId!,
        channelId: widget.channelId!,
      );
    } catch (e) {
      if (mounted && !_routeDeactivated) {
        HollowToast.show(context,
            friendlyError(e, fallback: "Sync didn't start. Try again."),
            type: HollowToastType.error);
      }
    } finally {
      if (mounted && !_routeDeactivated) setState(() => _retryingSync = false);
    }
  }

  /// The DM twin of the channel's older-history line, while this
  /// conversation's older messages arrive.
  Widget _buildDmOlderIndicator(HollowTheme hollow) {
    final all = ref.watch(dmOlderProgressProvider);
    final p = all[widget.peerId!] ??
        all[ref.watch(deviceLinkProvider).identityOf(widget.peerId!)];
    if (p == null) return const SizedBox.shrink();
    return Container(
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.md,
        vertical: HollowSpacing.xs,
      ),
      color: hollow.surface,
      child: OlderHistoryLine(progress: p),
    );
  }

  Widget _buildSyncIndicator(HollowTheme hollow) {
    final status = ref.watch(serverSyncStatusProvider(widget.serverId!));
    final older =
        ref.watch(syncProgressProvider)[widget.serverId!]?.older[widget.channelId];
    switch (status) {
      case _ when older != null &&
          status != ServerSyncStatus.failed &&
          status != ServerSyncStatus.retrying:
        return Container(
          padding: const EdgeInsets.symmetric(
            horizontal: HollowSpacing.md,
            vertical: HollowSpacing.xs,
          ),
          color: hollow.surface,
          child: OlderHistoryLine(progress: older),
        );
      case ServerSyncStatus.syncing:
      case ServerSyncStatus.retrying:
        final isRetrying = status == ServerSyncStatus.retrying;
        return Container(
          padding: const EdgeInsets.symmetric(
            horizontal: HollowSpacing.md,
            vertical: HollowSpacing.xs,
          ),
          color: hollow.surface,
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              HollowSpinner(color: isRetrying ? hollow.warning : null),
              const SizedBox(width: HollowSpacing.sm),
              Text(
                isRetrying ? 'Retrying sync...' : 'Syncing...',
                style: HollowTypography.caption.copyWith(
                  color: isRetrying ? hollow.warning : hollow.textSecondary,
                ),
              ),
            ],
          ),
        );
      case ServerSyncStatus.failed:
        return Container(
          padding: const EdgeInsets.symmetric(
            horizontal: HollowSpacing.md,
            vertical: HollowSpacing.xs,
          ),
          color: hollow.surface,
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              StatusDot(color: hollow.error, size: 8),
              const SizedBox(width: HollowSpacing.sm),
              Text(
                'Sync failed',
                style: HollowTypography.caption.copyWith(color: hollow.error),
              ),
              const SizedBox(width: HollowSpacing.sm),
              HollowButton.ghost(
                touch: true,
                loading: _retryingSync,
                onPressed: _retrySync,
                child: const Text('Retry'),
              ),
            ],
          ),
        );
      case ServerSyncStatus.synced:
      case ServerSyncStatus.idle:
      case ServerSyncStatus.connecting:
        return const SizedBox.shrink();
    }
  }

  /// Shared shell for both message lists: the freeze-aware display slice, the
  /// reversed-list plumbing and the empty state.
  Widget _buildMessageListShell<T>({
    required List<T> messages,
    required String? Function(T msg) messageIdOf,
    // The conversation's key in `unreadMarkerProvider`, so mobile draws the same
    // "new messages" line the desktop panes do (issue #54).
    required String markerKey,
    required bool Function(T msg) isMine,
    required Widget Function(List<T> messages, int revIndex,
            Map<String, int> indexById, int? unreadIndex)
        rowBuilder,
    // What an empty conversation that loaded fine shows.
    required Widget Function() conversationStart,
  }) {
    if (messages.isEmpty) {
      return chatHistoryPlaceholder(
        loaded: _historyLoaded,
        failed: _historyFailed,
        onRetry: _retryHistory,
        start: conversationStart,
      );
    }

    // Message id to chronological index, for findChildIndexCallback.
    final indexById = <String, int>{
      for (var i = 0; i < messages.length; i++)
        if (messageIdOf(messages[i]) != null) messageIdOf(messages[i])!: i,
    };
    // A reply to an album item lands on the album's row.
    for (final e in _albumAnchors.entries) {
      final anchorIndex = indexById[e.value];
      if (anchorIndex != null) indexById.putIfAbsent(e.key, () => anchorIndex);
    }

    final visit = ref.watch(unreadMarkerProvider)[markerKey];
    final seen = visit?.from;
    // A peeked row is never unread (T5).
    final peekIds = _peek?.ids ?? const <String>{};
    final unreadIndex = unreadDividerIndex(
      count: messages.length,
      entrySeenId: seen == null ? null : _albumAnchors[seen] ?? seen,
      messageIdAt: (i) => messageIdOf(messages[i]),
      isMineAt: (i) => isMine(messages[i]) || peekIds.contains(messageIdOf(messages[i])),
      isLiveAt: (i) => visit?.live.contains(messageIdOf(messages[i])) ?? false,
    );

    return NotificationListener<ScrollNotification>(
      onNotification: (n) {
        _dismissOnDragToOlder(n);
        return _pager?.onScrollNotification(n) ??
            _dmPager?.onScrollNotification(n) ??
            false;
      },
      child: reversedChatList(
      context: context,
      itemScrollController: _scrollController,
      itemPositionsListener: _positionsListener,
      itemCount: messages.length,
      indexByMessageId: indexById,
      // No SelectionArea on mobile: it would fight LongPressMessage.
      selectionArea: false,
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.sm,
        vertical: HollowSpacing.sm,
      ),
      // Touch keeps the jump buttons, never the drag track (issue #54).
      onJumpToNewest: _scrollToBottom,
      itemBuilder: (context, revIndex) =>
          rowBuilder(messages, revIndex, indexById, unreadIndex),
      ),
    );
  }

  /// The DM's person, whose calls the list places between its rows.
  String get _callPeer =>
      ref.read(deviceLinkProvider).identityOf(widget.peerId!);

  /// A DM with someone we blocked shows the notice in place of the chat.
  bool _watchDmPeerBlocked() =>
      widget.isDm &&
      ref.watch(blockedUsersProvider).contains(
          ref.watch(deviceLinkProvider).identityOf(widget.peerId!));

  Widget _buildDmMessages() {
    if (_watchDmPeerBlocked()) {
      return BlockedConversationNotice(
        masterId: ref.read(deviceLinkProvider).identityOf(widget.peerId!),
        displayName: displayNameFor(ref.read(profileProvider), widget.peerId!),
        touch: true,
      );
    }
    // Per-conversation select: the map is replaced wholesale on every insert, so
    // watching it rebuilds this list for activity in any conversation.
    final allMessages =
        ref.watch(chatProvider.select((m) => m[widget.peerId!])) ?? [];
    final messages = _displayMessages(allMessages);
    _dmPager?.shown = messages;

    // Following re-pins to the newest row; reading history freezes the display.
    ref.listen<Map<String, List<ChatMessage>>>(
        chatProvider, _onDmMessagesChanged);

    return _buildMessageListShell<ChatMessage>(
      messages: messages,
      messageIdOf: (m) => m.messageId,
      markerKey: dmMarkerKey(widget.peerId!),
      isMine: (m) => m.isMe,
      rowBuilder: _buildDmRow,
      conversationStart: () {
        final savedId = ref.watch(savedMessagesPeerIdProvider);
        return dmConversationStart(
          calls: ref.watch(dmTimelineMarksProvider(_callPeer)),
          isSavedMessages: savedId != null &&
              ref.watch(deviceLinkProvider).identityOf(widget.peerId!) ==
                  savedId,
          name: displayNameFor(ref.watch(profileProvider), widget.peerId!),
        );
      },
    );
  }

  void _onDmMessagesChanged(
      Map<String, List<ChatMessage>>? prev, Map<String, List<ChatMessage>> next) {
    if (!mounted || _routeDeactivated) return;
    final before = prev?[widget.peerId!] ?? const <ChatMessage>[];
    final after = next[widget.peerId!] ?? const <ChatMessage>[];
    if (identical(before, after)) return;
    // A reader at the top may read again: rows can land below the oldest one.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && !_routeDeactivated) _dmPager?.onPositions();
    });
    String? idOf(ChatMessage m) => m.messageId;
    if (_frozenLen != null) {
      // Older rows on top, the far ones let go, or a row deleted: the freeze
      // keeps ending at the same row.
      _frozenLen = frozenLenAfterBy(before, after, _frozenLen, idOf);
      return;
    }
    if (!endsInNewRow(before, after, idOf)) return;
    if (!_isInAutoScrollZone) {
      _frozenLen = frozenLenAfterBy(before, after, before.length, idOf);
      return;
    }
    // Following at the bottom, so what came in is seen.
    _jumpToBottom();
    _markSeen(late: false);
  }

  /// Sticker-run tiling candidates. The two message types carry the same fields
  /// under different classes, so the predicate is written twice rather than made
  /// generic over an interface neither model has.
  bool _dmTileCandidate(ChatMessage m) => stickerTileCandidate(
        text: m.text,
        hasReply: m.replyToMid != null,
        hasReactions: m.reactions.isNotEmpty,
        hasFile: m.fileAttachment != null,
        isEdited: m.editedAt != null,
      );

  bool _channelTileCandidate(ChannelChatMessage m) => stickerTileCandidate(
        text: m.text,
        hasReply: m.replyToMid != null,
        hasReactions: m.reactions.isNotEmpty,
        hasFile: m.fileAttachment != null,
        isEdited: m.editedAt != null,
      );

  Widget _buildDmRow(List<ChatMessage> messages, int revIndex,
      Map<String, int> indexById, int? unreadIndex) {
    // Map the reversed builder index back to chronological order; all row logic
    // below stays in chronological terms.
    final index = messages.length - 1 - revIndex;
    final msg = messages[index];
    final prev = index > 0 ? messages[index - 1] : null;
    final profiles = ref.watch(profileProvider);
    final calls = callRecordsAround(
      records: ref.watch(dmTimelineMarksProvider(_callPeer)),
      previous: prev?.timestamp,
      current: msg.timestamp,
      isNewest: index == messages.length - 1,
      historyComplete:
          (ref.read(chatProvider)[widget.peerId!]?.length ?? 0) <
                  kCallRecordWindow ||
              ref.read(chatProvider.notifier).olderDone(widget.peerId!),
    );

    // A call line between two messages breaks the run, like a new sender.
    final showHeader = prev == null ||
        calls.before.isNotEmpty ||
        !shouldGroup(
          currentIsMe: msg.isMe,
          previousIsMe: prev.isMe,
          currentTime: msg.timestamp,
          previousTime: prev.timestamp,
        );

    final localPeerId = ref.read(identityProvider).peerId ?? '';
    final senderName =
        msg.isMe ? 'You' : displayNameFor(profiles, widget.peerId!);

    // Edit mode: show inline editor instead of bubble.
    if (_editingMessageId != null && _editingMessageId == msg.messageId) {
      return _editRow(
        showDate: shouldShowDateSeparator(msg.timestamp, prev?.timestamp),
        timestamp: msg.timestamp,
        originalText: msg.text,
        onSave: (newText) {
          _submitEdit(msg.messageId!, newText);
          setState(() => _editingMessageId = null);
        },
      );
    }

    // The linear scan runs only for rows that ARE replies, and only when the
    // per-conversation list itself changed.
    String? replySenderId;
    String? replySender;
    String? replyText;
    if (msg.replyToMid != null) {
      final idx = indexById[msg.replyToMid] ?? -1;
      if (idx != -1) {
        final original = _dmItemById(messages[idx], msg.replyToMid!);
        replyText = _dmPreview(original);
        final origSenderId = original.isMe ? localPeerId : widget.peerId!;
        replySenderId = origSenderId;
        replySender = displayNameFor(profiles, origSenderId);
      }
    }

    final next = index + 1 < messages.length ? messages[index + 1] : null;
    final tiling = stickerTilingFor(
      selfIsSticker: _dmTileCandidate(msg),
      prevIsSticker: prev != null && _dmTileCandidate(prev),
      groupedWithPrev: !showHeader,
      nextIsSticker: next != null && _dmTileCandidate(next),
      groupedWithNext: next != null &&
          shouldGroup(
            currentIsMe: next.isMe,
            previousIsMe: msg.isMe,
            currentTime: next.timestamp,
            previousTime: msg.timestamp,
          ),
    );

    final bubble = LongPressMessage(
      onLongPress: () => _showDmActions(msg, senderName, localPeerId),
      child: MessageBubble(
        message: msg,
        peerId: widget.peerId!,
        showHeader: showHeader,
        album: _dmAlbums.itemsFor(msg.messageId) == null
            ? null
            : dmAlbumItems(_dmAlbums.itemsFor(msg.messageId)!,
                localPeerId: localPeerId, peerId: widget.peerId!),
        isHighlighted: _highlightIndex == index,
        replyToSenderId: replySenderId,
        replyToSenderName: replySender,
        replyToText: replyText,
        onReplyTap: msg.replyToMid == null
            ? null
            : () => _jumpToMessageId(msg.replyToMid!),
        onToggleReaction: msg.messageId != null
            ? (emoji) => _toggleDmReaction(msg, emoji)
            : null,
        tileWithPrev: tiling.prev,
        tileWithNext: tiling.next,
      ),
    );

    return dateSeparatedChatRow(
      rowKey: msg.messageId ?? index,
      timestamp: msg.timestamp,
      prevTimestamp: prev?.timestamp,
      showHeader: showHeader,
      unreadDivider: index == unreadIndex,
      callsBefore: calls.before,
      callsAfter: calls.after,
      child: bubble,
    );
  }

  /// The inline editor as a list row, with the date separator preserved.
  Widget _editRow({
    required bool showDate,
    required DateTime timestamp,
    required String originalText,
    required void Function(String) onSave,
  }) {
    final editWidget = _buildEditView(
      originalText: originalText,
      onSave: onSave,
      onCancel: () => setState(() => _editingMessageId = null),
    );
    return showDate
        ? Column(mainAxisSize: MainAxisSize.min, children: [
            DateSeparator(date: timestamp),
            editWidget,
          ])
        : editWidget;
  }

  String _attachmentPreviewText(FileAttachment? att, String text) =>
      messagePreviewText(text, attachment: att);

  /// A DM row's preview; an album row says what the whole album holds.
  String _dmPreview(ChatMessage msg) {
    final album = _dmAlbums.itemsFor(msg.messageId);
    if (album == null) return _attachmentPreviewText(msg.fileAttachment, msg.text);
    return albumPreviewText([for (final m in album) m.fileAttachment],
        caption: albumCaption([for (final m in album) m.text]));
  }

  String _channelPreview(ChannelChatMessage msg) {
    final album = _channelAlbums.itemsFor(msg.messageId);
    if (album == null) return _attachmentPreviewText(msg.fileAttachment, msg.text);
    return albumPreviewText([for (final m in album) m.fileAttachment],
        caption: albumCaption([for (final m in album) m.text]));
  }

  /// The message [messageId] names inside [row]: the row itself, or the album
  /// item a reply points at.
  ChatMessage _dmItemById(ChatMessage row, String messageId) {
    for (final m in _dmAlbums.itemsFor(row.messageId) ?? const <ChatMessage>[]) {
      if (m.messageId == messageId) return m;
    }
    return row;
  }

  ChannelChatMessage _channelItemById(ChannelChatMessage row, String messageId) {
    for (final m in _channelAlbums.itemsFor(row.messageId) ??
        const <ChannelChatMessage>[]) {
      if (m.messageId == messageId) return m;
    }
    return row;
  }

  /// Delete for the row's action sheet: one message, or after a confirm every
  /// item of the album it anchors.
  VoidCallback? _deleteActionFor(String? messageId, bool isMe, List<String?>? album) {
    if (messageId == null || !isMe) return null;
    if (album == null) return () => _deleteMessage(messageId);
    return () async {
      if (!await confirmDeleteAlbum(context, album.length)) return;
      for (final id in album) {
        if (id != null) await _deleteMessage(id);
      }
    };
  }

  Future<void> _toggleDmReaction(ChatMessage msg, String emoji) async {
    if (_notSent(msg.messageId)) return;
    final localPeerId = ref.read(identityProvider).peerId ?? '';
    final hasReacted = msg.reactions[emoji]?.contains(localPeerId) ?? false;
    final notifier = ref.read(chatProvider.notifier);
    try {
      if (hasReacted) {
        await notifier.removeReaction(widget.peerId!, msg.messageId!, emoji);
      } else {
        await notifier.addReaction(widget.peerId!, msg.messageId!, emoji);
      }
    } catch (e) {
      if (!mounted || _routeDeactivated) return;
      HollowToast.show(context,
          friendlyError(e, fallback: "Your reaction didn't go through. Try again."),
          type: HollowToastType.error);
    }
  }

  Future<void> _toggleChannelReaction(ChannelChatMessage msg, String emoji) async {
    if (_notSent(msg.messageId)) return;
    final localPeerId = ref.read(identityProvider).peerId ?? '';
    final hasReacted = msg.reactions[emoji]?.contains(localPeerId) ?? false;
    final notifier = ref.read(channelChatProvider.notifier);
    try {
      if (hasReacted) {
        await notifier.removeReaction(
            widget.serverId!, widget.channelId!, msg.messageId!, emoji);
      } else {
        await notifier.addReaction(
            widget.serverId!, widget.channelId!, msg.messageId!, emoji);
      }
    } catch (e) {
      if (!mounted || _routeDeactivated) return;
      HollowToast.show(context,
          friendlyError(e, fallback: "Your reaction didn't go through. Try again."),
          type: HollowToastType.error);
    }
  }

  Widget _buildChannelMessages() {
    // Per-channel select: the map is replaced wholesale on every insert, so
    // watching it rebuilds this list for activity in any channel.
    final allMessages =
        ref.watch(channelChatProvider.select((m) => m[_channelKey])) ?? [];
    // Re-runs the blocked-author filter the moment a block lands.
    ref.watch(blockedUsersProvider);
    ref.watch(channelPeekProvider.select((m) => m[_channelKey]));
    final messages = _displayMessages(allMessages);
    _pager?.shown = messages;
    // Peeked rows put below the screen keep the row on screen in place; a page that
    // grew the list looks again.
    ref.listen<ChannelPeek?>(channelPeekProvider.select((m) => m[_channelKey]), (prev, next) {
      _pager?.holdPlace();
      if (prev?.rows.length != next?.rows.length || prev?.nudge != next?.nudge) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted && !_routeDeactivated) _pager?.onPositions();
        });
      }
    });

    ref.listen(channelChatProvider, _onChannelMessagesChanged);
    ref.listen<ChannelWindow?>(
        channelWindowProvider.select((m) => m[_channelKey]), _onWindowChanged);
    // A block can hide every row in memory: read on until one shows.
    ref.listen(blockedUsersProvider, (_, _) {
      _pager?.revealPastHidden().catchError((_) {});
    });

    ref
        .read(postMentionsProvider(widget.serverId!).notifier)
        .judge(messages);
    final mentions = ref.watch(postMentionsProvider(widget.serverId!));

    return _buildMessageListShell<ChannelChatMessage>(
      messages: messages,
      messageIdOf: (m) => m.messageId,
      markerKey: channelMarkerKey(widget.serverId!, widget.channelId!),
      isMine: (m) => m.isMe,
      rowBuilder: (messages, revIndex, indexById, unreadIndex) =>
          _buildChannelRow(
              messages, revIndex, indexById, unreadIndex, mentions),
      conversationStart: () => channelConversationStart(
          widget.channelName ?? 'channel',
          serverId: widget.serverId!,
          channelId: widget.channelId!),
    );
  }

  void _onChannelMessagesChanged(
      Map<String, List<ChannelChatMessage>>? prev,
      Map<String, List<ChannelChatMessage>> next) {
    if (!mounted || _routeDeactivated) return;
    final before = prev?[_channelKey] ?? const <ChannelChatMessage>[];
    final after = next[_channelKey] ?? const <ChannelChatMessage>[];
    if (identical(before, after)) return;
    final grew = after.length > before.length;
    if (_frozenLen != null) {
      // Older rows on top, a trim or a delete: the freeze keeps ending at the same row.
      _frozenLen = frozenLenAfter(before, after, _frozenLen);
    } else if (grew && !_window.detached && !_isInAutoScrollZone) {
      // Freeze at the newest row shown before the growth (rows put on top stay).
      _frozenLen = frozenLenAfter(before, after, before.length);
    }
    // Reading back (frozen, or far back): rows filled in or deleted below what is on
    // screen must not move it.
    if (_frozenLen != null || _window.detached || !_isInAutoScrollZone) {
      _pager?.holdPlace();
    }
    if (!grew) return;
    // My optimistic send and a sibling's both land here, so the cooldown pill is
    // re-derived from the list rather than from send-time state.
    _recomputeSlowMode();
    if (_frozenLen != null || _window.detached) return;
    // Not the bare jump: this also marks the arrival seen.
    _scrollToBottom();
  }

  /// A window letting its newest rows go holds arrivals itself, so nothing is frozen;
  /// a jump back to the newest rows lands at the bottom.
  void _onWindowChanged(ChannelWindow? prev, ChannelWindow? next) {
    if (!mounted || _routeDeactivated || next == null) return;
    if (next.detached && _frozenLen != null) _frozenLen = null;
    if (prev != null && next.resetSeq != prev.resetSeq) _scrollToBottom();
    if (prev?.ownPastEndMs != next.ownPastEndMs) _recomputeSlowMode();
  }

  Widget _buildChannelRow(List<ChannelChatMessage> messages, int revIndex,
      Map<String, int> indexById, int? unreadIndex,
      Map<PostWords, bool> mentions) {
    // Map the reversed builder index back to chronological order.
    final index = messages.length - 1 - revIndex;
    final msg = messages[index];
    final prev = index > 0 ? messages[index - 1] : null;
    final profiles = ref.watch(profileProvider);
    final peek = _peek;
    final peekIds = peek?.ids ?? const <String>{};
    final peeked = peekIds.contains(msg.messageId);

    // Grouping collapses each sender to its MASTER, or a person writing from two
    // devices reads as two people under a raw device id.
    final links = ref.watch(deviceLinkProvider);
    final curSender = links.identityOf(msg.senderId);

    final showHeader = prev == null ||
        !shouldGroup(
          currentIsMe: msg.isMe,
          previousIsMe: prev.isMe,
          currentTime: msg.timestamp,
          previousTime: prev.timestamp,
          currentSenderId: curSender,
          previousSenderId: links.identityOf(prev.senderId),
        );

    final localPeerId = ref.read(identityProvider).peerId ?? '';
    final senderName = displayNameFor(profiles, curSender);

    // Edit mode: show inline editor instead of bubble.
    if (_editingMessageId != null && _editingMessageId == msg.messageId) {
      return _editRow(
        showDate: shouldShowDateSeparator(msg.timestamp, prev?.timestamp),
        timestamp: msg.timestamp,
        originalText: msg.text,
        onSave: (newText) {
          _submitEdit(msg.messageId!, newText);
          setState(() => _editingMessageId = null);
        },
      );
    }

    // Look up reply target for this message.
    String? replySenderId;
    String? replySender;
    String? replyText;
    if (msg.replyToMid != null) {
      final idx = indexById[msg.replyToMid] ?? -1;
      if (idx != -1) {
        final original = _channelItemById(messages[idx], msg.replyToMid!);
        replyText = _channelPreview(original);
        replySenderId = links.identityOf(original.senderId);
        replySender = displayNameFor(profiles, replySenderId);
      }
    }

    final next = index + 1 < messages.length ? messages[index + 1] : null;
    final tiling = stickerTilingFor(
      selfIsSticker: _channelTileCandidate(msg),
      prevIsSticker: prev != null && _channelTileCandidate(prev),
      groupedWithPrev: !showHeader,
      nextIsSticker: next != null && _channelTileCandidate(next),
      groupedWithNext: next != null &&
          shouldGroup(
            currentIsMe: next.isMe,
            previousIsMe: msg.isMe,
            currentTime: next.timestamp,
            previousTime: msg.timestamp,
            currentSenderId: links.identityOf(next.senderId),
            previousSenderId: curSender,
          ),
    );

    final bubble = LongPressMessage(
      // A peeked row is read-only: copy its text, nothing else.
      onLongPress: peeked
          ? () => showMobileMessageActions(
                context: context,
                messageText: msg.text,
                senderName: senderName,
                timestamp: _formatTime(msg.timestamp),
                isMe: false,
                onCopy: _copyActionFor(msg.text),
              )
          : () => _showChannelActions(msg, senderName, localPeerId),
      child: ChannelMessageBubble(
        message: msg,
        serverId: widget.serverId!,
        showHeader: showHeader,
        album: _channelAlbums.itemsFor(msg.messageId) == null
            ? null
            : channelAlbumItems(_channelAlbums.itemsFor(msg.messageId)!,
                identityOf: links.identityOf),
        isHighlighted: _highlightIndex == index,
        isMentioned: !msg.isMe && (mentions[postWords(msg)] ?? false),
        replyToSenderId: replySenderId,
        replyToSenderName: replySender,
        replyToText: replyText,
        onReplyTap: msg.replyToMid == null
            ? null
            : () => _jumpToMessageId(msg.replyToMid!),
        onToggleReaction: !peeked && msg.messageId != null
            ? (emoji) => _toggleChannelReaction(msg, emoji)
            : null,
        tileWithPrev: tiling.prev,
        tileWithNext: tiling.next,
      ),
    );

    final row = dateSeparatedChatRow(
      rowKey: msg.messageId ?? index,
      timestamp: msg.timestamp,
      prevTimestamp: prev?.timestamp,
      showHeader: showHeader,
      unreadDivider: index == unreadIndex,
      child: bubble,
    );
    return peekRow(
      context,
      serverId: widget.serverId!,
      peek: peek,
      peekIds: peekIds,
      messages: messages,
      index: index,
      row: row,
      onOlderAgain: () => ref.read(channelPeekProvider.notifier).loadOlder(widget.serverId!, widget.channelId!, again: true),
      onNewerAgain: () => ref.read(channelPeekProvider.notifier).loadNewer(widget.serverId!, widget.channelId!, again: true),
    );
  }

  void _showDmActions(ChatMessage msg, String senderName, String localPeerId) {
    final album = _dmAlbums.itemsFor(msg.messageId);
    // An album row's file actions would act on its first item only; the viewer
    // offers them per item instead.
    final file = album == null ? msg.fileAttachment : null;
    showMobileMessageActions(
      context: context,
      messageText: _dmPreview(msg),
      saveAsset: _saveAssetFor(msg.text),
      senderName: senderName,
      timestamp: _formatTime(msg.timestamp),
      isMe: msg.isMe,
      serverId: widget.serverId,
      onReply: _replyActionFor(msg.messageId, senderName, _dmPreview(msg)),
      onEdit: _editActionFor(msg.messageId, msg.isMe, msg.fileAttachment),
      onDelete: _deleteActionFor(msg.messageId, msg.isMe,
          album == null ? null : [for (final m in album) m.messageId]),
      onCopy: _copyActionFor(msg.text),
      onDownload: _downloadActionFor(file),
      fileAction: _fileActionFor(file),
      onStopWaiting: _stopWaitingActionFor(file),
      onReaction: msg.messageId != null && !_notSent(msg.messageId)
          ? (emoji) => _toggleDmReaction(msg, emoji)
          : null,
      onInfo: msg.messageId != null && !_notSent(msg.messageId)
          ? () => _showDmProof(msg, senderName, localPeerId)
          : null,
      onReport: reportMessageAction(context,
          isMe: msg.isMe,
          senderMaster: ref.read(deviceLinkProvider).identityOf(widget.peerId!),
          displayName: senderName),
    );
  }

  void _showDmProof(ChatMessage msg, String senderName, String localPeerId) {
    final senderId = msg.isMe ? localPeerId : widget.peerId!;
    showMessageProofDialog(
      context,
      MessageProofData(
        senderPeerId: senderId,
        senderDisplayName: senderName,
        text: msg.text,
        timestampMs: (msg.editedAt ?? msg.timestamp).millisecondsSinceEpoch,
        signature: msg.signature,
        publicKey: msg.publicKey,
        messageId: msg.messageId,
        context: msg.isMe ? widget.peerId! : localPeerId,
        msgType: 'dm',
        fileAttachment: msg.fileAttachment,
      ),
    );
  }

  void _showChannelActions(
      ChannelChatMessage msg, String senderName, String localPeerId) {
    final album = _channelAlbums.itemsFor(msg.messageId);
    final file = album == null ? msg.fileAttachment : null;
    showMobileMessageActions(
      context: context,
      messageText: _channelPreview(msg),
      saveAsset: _saveAssetFor(msg.text),
      senderName: senderName,
      timestamp: _formatTime(msg.timestamp),
      isMe: msg.isMe,
      serverId: widget.serverId,
      onReply: _replyActionFor(msg.messageId, senderName, _channelPreview(msg)),
      onEdit: _editActionFor(msg.messageId, msg.isMe, msg.fileAttachment),
      onDelete: _deleteActionFor(msg.messageId, msg.isMe,
          album == null ? null : [for (final m in album) m.messageId]),
      onCopy: _copyActionFor(msg.text),
      onDownload: _downloadActionFor(file),
      fileAction: _fileActionFor(file),
      onStopWaiting: _stopWaitingActionFor(file),
      onReaction: msg.messageId != null && !_notSent(msg.messageId)
          ? (emoji) => _toggleChannelReaction(msg, emoji)
          : null,
      onInfo: msg.messageId != null && !_notSent(msg.messageId)
          ? () => _showChannelProof(msg, senderName)
          : null,
      onPin: _pinActionFor(msg.messageId),
      onReport: reportMessageAction(context,
          isMe: msg.isMe,
          senderMaster: ref.read(deviceLinkProvider).identityOf(msg.senderId),
          displayName: senderName),
      isPinned: msg.messageId != null &&
          ref.read(pinRowActionProvider((_channelKey, msg.messageId!))) ==
              PinAction.unpin,
    );
  }

  void _showChannelProof(ChannelChatMessage msg, String senderName) {
    showMessageProofDialog(
      context,
      MessageProofData(
        // The send side signs with the MASTER id, so the proof must verify
        // against the master or a multi-device sender reads as invalid.
        senderPeerId: ref.read(deviceLinkProvider).identityOf(msg.senderId),
        senderDisplayName: senderName,
        text: msg.text,
        timestampMs: (msg.editedAt ?? msg.timestamp).millisecondsSinceEpoch,
        signature: msg.signature,
        publicKey: msg.publicKey,
        messageId: msg.messageId,
        context: '${widget.serverId!}:${widget.channelId!}',
        msgType: 'ch',
        fileAttachment: msg.fileAttachment,
      ),
    );
  }

  // Action-sheet callback factories; null hides the affordance.

  /// Whether [messageId] is a file of ours that has no post, not sent or on its way:
  /// nobody else knows its id, so it can only be sent again or deleted.
  bool _notSent(String? messageId) =>
      ref.read(notSentIdsProvider).contains(messageId);

  VoidCallback? _replyActionFor(String? messageId, String senderName,
      String text) =>
      messageId != null && !_notSent(messageId)
          ? () => _setReply(messageId, senderName, text)
          : null;

  VoidCallback? _editActionFor(
          String? messageId, bool isMe, FileAttachment? attachment) =>
      messageId != null && isMe && attachment == null
          ? () => _startEditing(messageId)
          : null;

  /// "Save to my GIFs" / "Save to my stickers" for a message that shows one.
  ({String label, VoidCallback onTap})? _saveAssetFor(String text) {
    final asset = savableAssetIn(text);
    if (asset == null) return null;
    return (
      label: saveAssetLabel(asset),
      onTap: () => saveAssetFromMessage(context, ref, asset),
    );
  }

  VoidCallback? _copyActionFor(String text) =>
      text.isNotEmpty && !text.startsWith(_kFilePrefix)
          ? () {
              Clipboard.setData(ClipboardData(text: text));
              HollowToast.show(context, 'Copied to clipboard',
                  type: HollowToastType.success);
            }
          : null;

  /// What the sheet's file row offers, mirroring the card. Read as the sheet
  /// opens, because the sheet is a snapshot rather than a live surface.
  FileBarAction _fileActionFor(FileAttachment? attachment) {
    if (attachment == null) return FileBarAction.download;
    return fileBarAction(
      attachment: attachment,
      transfer: ref.read(fileTransferProvider)[attachment.fileId],
    );
  }

  /// Cancels the outstanding ask and lets the card fall back to its plain
  /// Download button without waiting for the next event.
  VoidCallback? _stopWaitingActionFor(FileAttachment? attachment) {
    if (attachment == null) return null;
    return () async {
      try {
        await ref
            .read(fileTransferProvider.notifier)
            .stopWaitingForFile(attachment.fileId);
      } catch (e) {
        if (!mounted) return;
        HollowToast.show(context, friendlyError(e, fallback: "Couldn't stop the request. Try again."),
            type: HollowToastType.error);
      }
    };
  }

  VoidCallback? _downloadActionFor(FileAttachment? attachment) {
    if (attachment == null || !attachmentDownloadable(attachment)) {
      return null;
    }
    return () => saveOrDownloadAttachment(context, ref, attachment);
  }

  VoidCallback? _pinActionFor(String? messageId) {
    // messageId first, THEN the permission read.
    if (messageId == null || _notSent(messageId)) return null;
    final canPin = ref.read(myPermissionsProvider(widget.serverId!)).whenOrNull(
            data: (perms) => (perms & Permission.manageChannels) != 0) ??
        false;
    if (!canPin) return null;
    // A row kept under a pinned id that is not the pin offers no pin action.
    if (ref.read(pinRowActionProvider((_channelKey, messageId))) == PinAction.none) {
      return null;
    }
    return () => _togglePin(messageId);
  }

  Future<void> _togglePin(String messageId) async {
    final action = await ref
        .read(pinNotShownProvider.notifier)
        .actionNow(widget.serverId!, widget.channelId!, messageId);
    if (!mounted || _routeDeactivated || action == PinAction.none) return;
    final isPinned = action == PinAction.unpin;
    try {
      if (isPinned) {
        await crdt_api.unpinMessage(
          serverId: widget.serverId!,
          channelId: widget.channelId!,
          messageId: messageId,
        );
      } else {
        await crdt_api.pinMessage(
          serverId: widget.serverId!,
          channelId: widget.channelId!,
          messageId: messageId,
        );
      }
    } catch (e) {
      if (!mounted || _routeDeactivated) return;
      HollowToast.show(
          context,
          friendlyError(e,
              fallback: isPinned
                  ? "Couldn't unpin the message. Try again."
                  : "Couldn't pin the message. Try again."),
          type: HollowToastType.error);
    }
  }

  /// Deletes a message and toasts on failure. The action sheet is already popped
  /// by the time the await completes, so the toast uses this State's context.
  Future<void> _deleteMessage(String messageId) async {
    try {
      if (widget.isDm) {
        await ref
            .read(chatProvider.notifier)
            .deleteMessage(widget.peerId!, messageId);
      } else {
        await ref.read(channelChatProvider.notifier).deleteMessage(
            widget.serverId!, widget.channelId!, messageId);
      }
    } catch (e) {
      if (!mounted || _routeDeactivated) return;
      HollowToast.show(context,
          friendlyError(e, fallback: "Couldn't delete the message. Try again."),
          type: HollowToastType.error);
    }
  }

  /// Saves an edit and toasts on failure.
  Future<void> _submitEdit(String messageId, String newText) async {
    try {
      if (widget.isDm) {
        await ref
            .read(chatProvider.notifier)
            .editMessage(widget.peerId!, messageId, newText);
      } else {
        await ref.read(channelChatProvider.notifier).editMessage(
            widget.serverId!, widget.channelId!, messageId, newText);
      }
    } catch (e) {
      if (!mounted || _routeDeactivated) return;
      HollowToast.show(context,
          friendlyError(e, fallback: "Your edit didn't save. Try again."),
          type: HollowToastType.error);
      return;
    }
    if (!mounted || _routeDeactivated) return;
    _resyncPreviewAfterEdit(messageId, newText);
  }

  void _clearSearch() {
    _searchController.clear();
    _search.clear();
    _dmSearch.clear();
  }

  /// Closes search and scrolls to the hit. The index is against the DISPLAY
  /// list, possibly frozen, which is what [_scrollToMessage] takes.
  void _jumpToSearchHit(String? messageId) {
    final ids = widget.isDm
        ? [
            for (final m in _displayMessages(
                ref.read(chatProvider)[widget.peerId!] ??
                    const <ChatMessage>[]))
              m.messageId,
          ]
        : [
            for (final m in _displayMessages(
                ref.read(channelChatProvider)[_channelKey] ??
                    const <ChannelChatMessage>[]))
              m.messageId,
          ];
    final idx = messageId == null
        ? -1
        : ids.indexOf(_albumAnchors[messageId] ?? messageId);
    setState(() {
      _searchOpen = false;
      _clearSearch();
    });
    if (idx != -1) {
      _scrollToMessage(idx);
    } else if (messageId != null && !widget.isDm) {
      _jumpFar(messageId);
    }
  }

  /// The search field and its hits, the desktop panes' bar at touch size.
  Widget _buildSearchBar(HollowTheme hollow) {
    // Sized to the space left above the keyboard, or a small phone shows two
    // results while typing.
    final resultsHeight = ((MediaQuery.sizeOf(context).height -
                MediaQuery.viewInsetsOf(context).bottom) *
            0.35)
        .clamp(120.0, 360.0);
    final profiles = ref.watch(profileProvider);
    final Widget results;
    final String hint;
    if (widget.isDm) {
      final peer = widget.peerId!;
      final savedId = ref.watch(savedMessagesPeerIdProvider);
      final isSaved = savedId != null &&
          ref.watch(deviceLinkProvider).identityOf(peer) == savedId;
      final name = displayNameFor(profiles, peer);
      hint = isSaved ? 'Search in Saved messages' : 'Search in $name';
      results = ChatSearchResultsView<storage_api.StoredMessage>(
        results: _dmSearch,
        onRetry: () => _onSearch(_searchController.text),
        maxHeight: resultsHeight,
        // A DM has two sides, so the sender is a bool.
        itemBuilder: (msg) {
          final mine = msg.isMine || isSaved;
          return ChatSearchResultRow(
            name: mine ? 'You' : name,
            namePaint: mine
                ? ref.personNamePaint(
                    ref.watch(deviceLinkProvider)
                        .identityOf(ref.watch(identityProvider).peerId ?? ''),
                    hollow,
                    isSelf: true)
                : ref.namePaint(peer, hollow),
            time: DateTime.fromMillisecondsSinceEpoch(msg.timestamp.toInt()),
            text: messagePreviewText(msg.text),
            onTap: () => _jumpToSearchHit(msg.messageId),
          );
        },
      );
    } else {
      hint = _isConference
          ? 'Search this meeting'
          : 'Search in #${widget.channelName ?? 'channel'}';
      final links = ref.watch(deviceLinkProvider);
      final me = links.identityOf(ref.watch(identityProvider).peerId ?? '');
      final nicknames = ref.watch(serverNicknamesProvider(widget.serverId!));
      results = ChatSearchResultsView<storage_api.StoredChannelMessage>(
        results: _search,
        hidden: (hit) => ref.read(peerBlockedProvider(hit.senderId)),
        onRetry: () => _onSearch(_searchController.text),
        maxHeight: resultsHeight,
        itemBuilder: (msg) {
          // Collapse device to master so a result shows the person.
          final master = links.identityOf(msg.senderId);
          return ChatSearchResultRow(
            name: serverDisplayNameForPeer(profiles[master], master,
                nickname: nicknames[master] ?? ''),
            namePaint:
                ref.personNamePaint(master, hollow, isSelf: master == me),
            time: DateTime.fromMillisecondsSinceEpoch(msg.timestamp.toInt()),
            text: messagePreviewText(msg.text),
            onTap: () => _jumpToSearchHit(msg.messageId),
          );
        },
      );
    }
    return Container(
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.md,
        vertical: HollowSpacing.sm,
      ),
      decoration: BoxDecoration(
        color: hollow.surface,
        border: Border(bottom: BorderSide(color: hollow.border)),
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          HollowTextField(
            controller: _searchController,
            focusNode: _searchFocusNode,
            hintText: hint,
            autofocus: true,
            isDense: true,
            prefixIcon: const Icon(LucideIcons.search, size: 16),
            onChanged: _onSearch,
          ),
          results,
        ],
      ),
    );
  }

  /// Which message the edit field was last filled from: seeded once per edit,
  /// never per build, or any rebuild (a new message arriving) wipes what the
  /// user has typed.
  String? _editSeededFor;

  Widget _buildEditView({
    required String originalText,
    required void Function(String) onSave,
    required VoidCallback onCancel,
  }) {
    final hollow = HollowTheme.of(context);

    if (_editSeededFor != _editingMessageId) {
      _editSeededFor = _editingMessageId;
      _editController.text = originalText;
      _editController.selection = TextSelection.fromPosition(
        TextPosition(offset: originalText.length),
      );
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _editFocusNode.requestFocus();
      });
    }

    return Padding(
      padding: const EdgeInsets.symmetric(
        horizontal: HollowSpacing.lg,
        vertical: HollowSpacing.xs,
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          HollowTextField(
            controller: _editController,
            focusNode: _editFocusNode,
            maxLines: 5,
            minLines: 1,
            inputFormatters: [MessageByteLimitFormatter()],
            textInputAction: TextInputAction.newline,
            style: HollowTypography.bodyTouch.copyWith(color: hollow.textPrimary),
            hintText: 'Edit message',
          ),
          const SizedBox(height: HollowSpacing.sm),
          Row(
            mainAxisAlignment: MainAxisAlignment.end,
            children: [
              HollowButton.ghost(
                onPressed: onCancel,
                child: const Text('Cancel'),
              ),
              const SizedBox(width: HollowSpacing.sm),
              HollowButton.filled(
                onPressed: () {
                  final newText = _editController.text.trim();
                  if (newText.isNotEmpty && newText != originalText) {
                    onSave(newText);
                  } else {
                    onCancel();
                  }
                },
                child: const Text('Save'),
              ),
            ],
          ),
        ],
      ),
    );
  }

}

/// Below this a DM header cannot fit the Offline status beside its buttons.
const double _kDmHeaderFullWidth = 360;

/// A channel's glyph wherever the phone names it (its list row, its page's
/// header): voice, a lock for a restricted channel, else a hash.
IconData mobileChannelGlyph(ChannelInfo? channel, {bool live = false}) =>
    channel?.channelType == ChannelType.voice
        ? (live ? LucideIcons.volume2 : LucideIcons.volume1)
        : channel?.restricted ?? false
            ? LucideIcons.lock
            : LucideIcons.hash;

/// What slides in while a drag brings a channel back: the page's own header,
/// canvas and composer frame, until the page itself lands on the release.
class MobileChannelPagePreview extends ConsumerStatefulWidget {
  final String serverId;
  final String channelId;
  final String channelName;

  const MobileChannelPagePreview({
    super.key,
    required this.serverId,
    required this.channelId,
    required this.channelName,
  });

  @override
  ConsumerState<MobileChannelPagePreview> createState() =>
      _MobileChannelPagePreviewState();
}

class _MobileChannelPagePreviewState
    extends ConsumerState<MobileChannelPagePreview> {
  final _controller = EmoteComposerController();
  final _focus = FocusNode(canRequestFocus: false);
  final _link = LayerLink();

  @override
  void dispose() {
    _controller.dispose();
    _focus.dispose();
    super.dispose();
  }

  static void _inert() {}

  @override
  Widget build(BuildContext context) {
    final bg = ref.watch(backgroundProvider);
    return IgnorePointer(
      child: ExcludeSemantics(
        child: WallpaperBackdrop(
          // Read under the backdrop, as the page does: over a wallpaper its
          // canvas is clear.
          child: Builder(builder: (context) {
            final hollow = HollowTheme.of(context);
            return Scaffold(
              backgroundColor:
                  bg.hasBackground ? Colors.transparent : hollow.background,
              resizeToAvoidBottomInset: false,
              body: _UnderStatusBar(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    _MobileChatHeader(
                      serverId: widget.serverId,
                      channelId: widget.channelId,
                      channelName: widget.channelName,
                      onSearchToggle: _inert,
                      onMembers: _inert,
                      backToChannels: true,
                    ),
                    const Expanded(child: SizedBox.shrink()),
                    chatInputBarShell(
                      hollow,
                      flushTop: false,
                      child: ChatComposerRow(
                        controller: _controller,
                        focusNode: _focus,
                        layerLink: _link,
                        hintText: 'Message #${widget.channelName}',
                        onChanged: (_) {},
                        onKey: (_) => KeyEventResult.ignored,
                        onAttach: _inert,
                        onRecord: _inert,
                        onExpressions: (_) {},
                        onSend: _inert,
                        autofocus: false,
                      ),
                    ),
                    const MobileKeyboardSpacer(),
                  ],
                ),
              ),
            );
          }),
        ),
      ),
    );
  }
}

/// A chat page below the status bar, whose strip wears the header's colour: in
/// the canvas's it is a band over a header of another one (#156). Over a
/// wallpaper it stays clear, as the page is.
class _UnderStatusBar extends ConsumerWidget {
  final Widget child;

  const _UnderStatusBar({required this.child});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final wallpaper =
        ref.watch(backgroundProvider.select((bg) => bg.hasBackground));
    return Stack(
      fit: StackFit.passthrough,
      children: [
        Positioned(
          top: 0,
          left: 0,
          right: 0,
          height: MediaQuery.paddingOf(context).top,
          child: ColoredBox(
            color: wallpaper
                ? Colors.transparent
                : HollowTheme.of(context).surface,
          ),
        ),
        SafeArea(bottom: false, child: child),
      ],
    );
  }
}

class _MobileChatHeader extends ConsumerWidget {
  final String? peerId;
  final String? serverId;
  final String? channelId;
  final String? channelName;
  final VoidCallback? onSearchToggle;
  final bool searchOpen;

  /// Scrolls the chat to a message, for a pinned message tapped in the sheet.
  final void Function(String messageId)? onJumpToMessage;

  /// Opens the members panel.
  final VoidCallback? onMembers;

  /// Back lands on the server's channel list.
  final bool backToChannels;

  const _MobileChatHeader({
    this.peerId,
    this.serverId,
    this.channelId,
    this.channelName,
    this.onSearchToggle,
    this.searchOpen = false,
    this.onJumpToMessage,
    this.onMembers,
    this.backToChannels = false,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    // Watched because displayNameFor reads a static cache that triggers no
    // rebuild of its own.
    ref.watch(localNicknameProvider);
    final isDm = peerId != null;

    // Saved messages is a DM with our OWN master identity: a bookmark header, no
    // presence and no call buttons.
    final savedId = ref.watch(savedMessagesPeerIdProvider);
    final isSaved = isDm &&
        savedId != null &&
        ref.watch(deviceLinkProvider).identityOf(peerId!) == savedId;
    // Someone we blocked keeps only back, their name and the way to their
    // profile, where Unblock lives.
    final blocked = isDm && !isSaved && ref.watch(peerBlockedProvider(peerId!));

    return Container(
      // A floor, not a height: at large text sizes the name and status grow
      // the header instead of overflowing it.
      constraints: const BoxConstraints(minHeight: 56),
      decoration: BoxDecoration(
        color: hollow.surface,
        border: Border(bottom: BorderSide(color: hollow.border)),
      ),
      padding: const EdgeInsets.symmetric(horizontal: HollowSpacing.xs),
      child: LayoutBuilder(
        builder: (context, constraints) => Row(
          children: [
            HollowIconButton(
              icon: LucideIcons.arrowLeft,
              label: backToChannels ? 'Back to channels' : 'Back',
              size: 44,
              onPressed: () => Navigator.of(context).pop(),
            ),
            const SizedBox(width: HollowSpacing.xs),
            Expanded(
              child: _titleBlock(context, ref, hollow,
                  isDm: isDm, isSaved: isSaved, blocked: blocked),
            ),
            ..._trailingActions(context, ref, hollow,
                isDm: isDm,
                isSaved: isSaved,
                blocked: blocked,
                narrow: constraints.maxWidth < _kDmHeaderFullWidth),
          ],
        ),
      ),
    );
  }
  /// The avatar and names, tappable through to the person's profile in a DM.
  Widget _titleBlock(BuildContext context, WidgetRef ref, HollowTheme hollow,
      {required bool isDm, required bool isSaved, required bool blocked}) {
    final profiles = ref.watch(profileProvider);
    final String title;
    final String? subtitle;
    if (isSaved) {
      title = 'Saved messages';
      subtitle = null;
    } else if (isDm) {
      title = displayNameFor(profiles, peerId!);
      // A blocked person's status is their words too.
      subtitle = blocked ? null : profiles[peerId!]?.status;
    } else {
      title = channelName ?? 'Channel';
      subtitle = serverId == null
          ? null
          : ref.watch(serverListProvider.select((m) => m[serverId]?.name));
    }
    final nsfw = !isDm &&
        serverId != null &&
        ((ref.watch(serverIsNsfwProvider(serverId!)).valueOrNull ?? false) ||
            ref.watch(channelListProvider
                .select((c) => c[channelId]?.nsfw ?? false)));

    final leading = isSaved
        ? const SavedMessagesAvatar(size: 32)
        : isDm
            // The avatar opens the profile sheet: it wears the node link's dot.
            ? NodeLinkWarningDot(
                peerId: peerId!,
                inset: -HollowSpacing.xxs,
                child: PresenceAvatar(
                  peerId: peerId!,
                  size: 32,
                  online: !blocked && identityIsOnline(ref, peerId!),
                  ring: hollow.surface,
                ),
              )
            : Icon(
                // A meeting's chat has no channel list to read.
                serverId == null || serverId!.startsWith('conf:')
                    ? LucideIcons.hash
                    : mobileChannelGlyph(ref.watch(
                        serverChannelsProvider(serverId!)
                            .select((c) => c.valueOrNull?[channelId]))),
                size: 20,
                color: hollow.textTertiary);

    return HollowPressable(
      onTap: isDm && !isSaved
          ? () => showMobileProfileSheet(context, peerId: peerId!)
          : null,
      semanticLabel: isDm && !isSaved
          ? ref.watch(nodeLinkProblemProvider(
                  ref.watch(deviceLinkProvider).identityOf(peerId!)))
              ? 'Profile of $title, $kNodeLinkProblemLabel'
              : 'Profile of $title'
          : null,
      borderRadius: BorderRadius.circular(hollow.radiusMd),
      child: ConstrainedBox(
        constraints: const BoxConstraints(minHeight: 44),
        child: Row(
          children: [
            leading,
            const SizedBox(width: HollowSpacing.sm),
            Flexible(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  if (isDm && !isSaved)
                    Row(
                      children: [
                        Flexible(
                          child: PeerNameText(
                            name: title,
                            peerId: peerId!,
                            paint: ref.chosenNamePaintOf(
                                ref.watch(deviceLinkProvider).identityOf(peerId!),
                                hollow),
                            style: HollowTypography.subheading
                                .copyWith(color: hollow.textPrimary),
                          ),
                        ),
                        if (ref.watch(isPeerVerifiedProvider(peerId!))) ...[
                          const SizedBox(width: HollowSpacing.xs),
                          const VerifiedMark(),
                        ],
                      ],
                    )
                  else
                    Text(
                      title,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: HollowTypography.subheading
                          .copyWith(color: hollow.textPrimary),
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
            if (nsfw) ...[
              const SizedBox(width: HollowSpacing.sm),
              const NsfwBadge(),
            ],
          ],
        ),
      ),
    );
  }
  /// The DM's calls and search, or the channel's status, pins, members
  /// and search.
  List<Widget> _trailingActions(
      BuildContext context, WidgetRef ref, HollowTheme hollow,
      {required bool isDm,
      required bool isSaved,
      required bool blocked,
      required bool narrow}) {
    if (isDm) {
      final offline = ownLinkOfflineStatus(ref);
      return [
        // Our own link, or a dead link reads as the friend being offline. A
        // narrow phone sheds it before a control: the connection indicator
        // over every route already says so.
        if (offline != null && !narrow)
          Padding(
            padding: const EdgeInsets.only(right: HollowSpacing.xs),
            child: offline,
          ),
        // Saved messages hides the call buttons: you cannot call yourself.
        // Someone we blocked is not rung, searched or heard from.
        if (!isSaved && !blocked) _DmCallButtons(peerId: peerId!),
        if (onSearchToggle != null && !blocked) _searchButton(),
        // Mute lives in the profile sheet, beside the nickname, as on desktop.
      ];
    }
    final pinnedIds = serverId != null && channelId != null
        ? ref.watch(pinnedProvider)['$serverId:$channelId'] ?? const <String>[]
        : const <String>[];
    final pinCount = serverId != null && channelId != null
        ? ref.watch(shownPinCountProvider('$serverId:$channelId'))
        : 0;
    return [
      if (serverId != null)
        _MobileChannelStatus(serverId: serverId!, narrow: narrow),
      if (pinCount > 0)
        HollowIconButton(
          icon: LucideIcons.pin,
          count: '$pinCount',
          label: '$pinCount pinned',
          size: 44,
          onPressed: () => _showPinnedMessagesSheet(
              context, ref, serverId!, channelId!, pinnedIds),
        ),
      if (onMembers != null)
        HollowIconButton(
          icon: LucideIcons.users,
          label: 'Members',
          size: 44,
          onPressed: onMembers,
        ),
      if (onSearchToggle != null) _searchButton(),
    ];
  }

  Widget _searchButton() => HollowIconButton(
        icon: LucideIcons.search,
        label: 'Search messages',
        size: 44,
        selected: searchOpen,
        onPressed: onSearchToggle,
      );
  void _showPinnedMessagesSheet(
    BuildContext context,
    WidgetRef ref,
    String serverId,
    String channelId,
    List<String> pinnedIds,
  ) {
    showPinnedMessages(
      context,
      serverId: serverId,
      channelId: channelId,
      pinnedIds: pinnedIds,
      preview: (msg) => messagePreviewText(msg.text,
          attachment: msg.fileAttachment, singleLine: false),
      onJump: (id) => onJumpToMessage?.call(id),
      touch: true,
    );
  }
}

/// Encrypted or Offline status for the mobile channel header: a server channel
/// is Encrypted once any other member is online, since they are already inside
/// the MLS group. Members are master-keyed, so devices collapse to their master.
class _MobileChannelStatus extends ConsumerWidget {
  final String serverId;

  /// A narrow phone sheds the long refused status before a control: the
  /// connection indicator over every route already says it.
  final bool narrow;

  const _MobileChannelStatus({required this.serverId, required this.narrow});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final online = ref.watch(onlineIdentitiesProvider);
    final membersAsync = ref.watch(serverMembersProvider(serverId));
    final localPeerId = ref.watch(identityProvider).peerId;
    // "Offline" describes OUR link, never an empty room.
    if (narrow &&
        ref.watch(overallConnectionProvider) == OverallConnection.refused) {
      return const SizedBox.shrink();
    }
    final linkDown = _offlineOnly(ref);
    if (linkDown != null) return linkDown;

    return membersAsync.when(
      data: (members) {
        final anyOnline = members.any((m) =>
            m.peerId != localPeerId && online.contains(m.peerId));
        final isCustomRelay =
            ref.watch(relayDomainProvider) != kDefaultRelayDomain;
        final ConnectionStage stage;
        if (anyOnline) {
          stage = ConnectionStage.encrypted;
        } else if (isCustomRelay) {
          stage = ConnectionStage.customNetwork;
        } else {
          stage = ConnectionStage.alone;
        }
        // Healthy is silent.
        if (stage == ConnectionStage.encrypted) return const SizedBox.shrink();
        return Padding(
          padding: const EdgeInsets.only(right: HollowSpacing.xs),
          child: ConnectionProgress(
            key: ValueKey('mob-chan-conn-$serverId-${stage.index}'),
            stage: stage,
          ),
        );
      },
      // Without the member list only our own link is known, and it is up.
      loading: () => const SizedBox.shrink(),
      error: (_, _) => const SizedBox.shrink(),
    );
  }

  Widget? _offlineOnly(WidgetRef ref) {
    final offline = ownLinkOfflineStatus(ref);
    if (offline == null) return null;
    return Padding(
      padding: const EdgeInsets.only(right: HollowSpacing.xs),
      child: offline,
    );
  }
}

/// Starts a DM call and opens the call screen: the one phone path, shared by
/// the chat header and the Friends tab's sheet. The checks are the desktop's
/// (TURN, the leave-the-room confirm), through [startDmCallFlow].
Future<void> startMobileDmCall(
    BuildContext context, WidgetRef ref, String peerId,
    {bool withVideo = false}) async {
  final master = ref.read(deviceLinkProvider).identityOf(peerId);
  final nav = Navigator.of(context, rootNavigator: true);
  await startDmCallFlow(context, ref, master, withVideo: withVideo);
  final call = ref.read(callProvider);
  if (call.status == CallStatus.idle || call.peerId == null) return;
  if (ref.read(deviceLinkProvider).identityOf(call.peerId!) != master) return;
  openMobileDmCall(nav, master);
}

/// Voice and video call. They step aside while a call is up: the call bar
/// under the header is how you get back to it.
class _DmCallButtons extends ConsumerWidget {
  final String peerId;
  const _DmCallButtons({required this.peerId});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final isOnline = identityIsOnline(ref, peerId);
    final inCall =
        ref.watch(callProvider.select((c) => c.status != CallStatus.idle));
    final elsewhere = ref.watch(callElsewhereProvider);
    final master = ref.watch(deviceLinkProvider).identityOf(peerId);
    if (inCall || (elsewhere != null && elsewhere.isDmCall && elsewhere.peer == master)) {
      return const SizedBox.shrink();
    }
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        HollowIconButton(
          icon: LucideIcons.phone,
          label: 'Voice call',
          size: 44,
          onPressed:
              isOnline ? () => startMobileDmCall(context, ref, peerId) : null,
        ),
        HollowIconButton(
          icon: LucideIcons.video,
          label: 'Video call',
          size: 44,
          onPressed: isOnline
              ? () => startMobileDmCall(context, ref, peerId, withVideo: true)
              : null,
        ),
      ],
    );
  }
}

class _TypingBar extends ConsumerWidget {
  final String contextKey;
  final Widget child;

  const _TypingBar({required this.contextKey, required this.child});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final typingPeers = ref.watch(typingProvider)[contextKey] ?? {};
    // Collapses devices to their master and excludes every device of ours; see
    // [typingMastersFor].
    final masters = typingPeers.isEmpty
        ? const <String>{}
        : typingMastersFor(ref, typingPeers);
    final profiles = ref.watch(profileProvider);
    final hollow = HollowTheme.of(context);
    final names = <String>[];
    final paints = <NamePaint>[];
    for (final master in masters) {
      final name = displayNameFor(profiles, master);
      if (names.contains(name)) continue;
      names.add(name);
      paints.add(ref.namePaint(master, hollow));
    }
    return TypingIndicatorHost(names: names, paints: paints, child: child);
  }
}

/// A single @mention autocomplete candidate (server member or @everyone).
class _MobileMentionCandidate {
  final String peerId; // empty for @everyone
  final String displayName;

  /// What picking it writes: [displayName] may be our private nickname.
  final String sentName;
  const _MobileMentionCandidate({
    required this.peerId,
    required this.displayName,
    required this.sentName,
  });
}

