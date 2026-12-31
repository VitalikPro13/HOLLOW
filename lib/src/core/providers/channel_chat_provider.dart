import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/album_grouping.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/moderation_format.dart';
import 'package:hollow/src/core/providers/channel_on_screen_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/deleted_messages_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/service_providers.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';
import 'package:hollow/src/rust/api/conference.dart' as conference_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

/// The pins a channel's own rows answer, as the node judges them: the rows shown, and
/// the pinned ids kept here that are not the pin.
typedef PinnedRead = ({List<ChannelChatMessage> rows, Set<String> notShown});

/// Manages channel message state, keyed by "serverId:channelId".
class ChannelChatNotifier
    extends Notifier<Map<String, List<ChannelChatMessage>>> {
  @override
  Map<String, List<ChannelChatMessage>> build() => {};

  String _key(String serverId, String channelId) => '$serverId:$channelId';

  /// Send a message to a channel. Returns the generated message id so a caller
  /// that sent before its link preview finished can attach the card (issue #45).
  /// Conference chat returns its own RAM-only id, which no attach path uses.
  Future<String> sendMessage(String serverId, String channelId, String text,
      {String? replyToMid, network_api.LinkPreviewRef? linkPreview}) async {
    final networkService = ref.read(networkServiceProvider);
    final localPeerId = ref.read(identityProvider).peerId ?? 'unknown';

    // Conference chat ('conf:<id>' virtual servers) is RAM-ONLY: it rides the
    // conference MLS pipeline, never the channel send path. The message id
    // derives from the Rust Lamport stamp so a relay echo dedups by message_id.
    if (serverId.startsWith('conf:')) {
      final confId = serverId.substring('conf:'.length);
      final ts = await conference_api.conferenceSendChat(
          confId: confId, text: text);
      final confMid = 'conf-$localPeerId-$ts';
      _addMessage(
        serverId,
        channelId,
        ChannelChatMessage(
          senderId: localPeerId,
          text: text,
          isMe: true,
          timestamp: DateTime.fromMillisecondsSinceEpoch(ts.toInt()),
          messageId: confMid,
        ),
      );
      return confMid;
    }

    final messageId = networkService.mintChannelMessageId(serverId, channelId);

    await networkService.sendChannelMessage(
      serverId: serverId,
      channelId: channelId,
      text: text,
      messageId: messageId,
      replyToMid: replyToMid,
      linkPreview: linkPreview,
    );

    final now = DateTime.now();
    final msg = ChannelChatMessage(
      senderId: localPeerId,
      text: text,
      isMe: true,
      timestamp: now,
      messageId: messageId,
      replyToMid: replyToMid,
      linkPreview: linkPreview,
    );
    _addMessage(serverId, channelId, msg);
    return messageId;
  }

  /// Receive a message from a peer in a channel; Rust deduplicates before
  /// emitting. [timestampMs] is the sender's original timestamp.
  /// False for a late one older than every row in memory with rows between them on
  /// disk ([ChatNotifier.receiveMessage] says why); scrolling up reads it.
  bool receiveMessage(String serverId, String channelId, String fromPeer,
      String text, int timestampMs, String messageId, String replyToMid,
      {network_api.LinkPreviewRef? linkPreview,
      String? signature,
      String? publicKey,
      String? albumId}) {
    final key = _key(serverId, channelId);
    final existing = state[key] ?? [];

    // Dedup by id only: two posts with the same words in one millisecond are
    // two messages.
    final ts = DateTime.fromMillisecondsSinceEpoch(timestampMs);
    if (messageId.isNotEmpty) {
      if (existing.any((m) => m.messageId == messageId)) return true;
      if (_isAbove(key, existing, ts)) {
        // A page being read may have begun before this one was stored.
        _refusedAt[key] = ++_pruneSeq;
        return false;
      }
    }

    final msg = ChannelChatMessage(
      senderId: fromPeer,
      text: text,
      isMe: false,
      timestamp: ts,
      messageId: messageId.isNotEmpty ? messageId : null,
      replyToMid: replyToMid.isNotEmpty ? replyToMid : null,
      linkPreview: linkPreview,
      signature: signature,
      publicKey: publicKey,
      albumId: albumId,
    );
    _addMessage(serverId, channelId, msg, persisted: true);
    // No DB save here — Rust already persisted before emitting the event.
    return true;
  }

  /// Whether a post of [at] lies above the [rows] an open pane reads, with others
  /// between them that only the database holds. A closed channel's rows are read
  /// anew when it opens.
  bool _isAbove(String key, List<ChannelChatMessage> rows, DateTime at) {
    final window = _window(key);
    return _moreAbove.contains(key) &&
        _openPanes.containsKey(key) &&
        !key.startsWith('conf:') &&
        !window.detached &&
        !window.olderDone &&
        at.isBefore(_oldestPost(rows)?.timestamp ?? at);
  }

  /// Hydrate signature, public key and (critically) timestamp on an existing
  /// in-memory message: the optimistic Dart `DateTime.now()` is replaced with
  /// Rust's exact value that the signature was computed over, or verification
  /// fails on machines with coarse OS timer resolution.
  void hydrateSignature(String serverId, String channelId, String messageId,
      int timestampMs, String? signature, String? publicKey) {
    final key = _key(serverId, channelId);
    final current = state[key];
    if (current == null) return;
    final idx = current.indexWhere((m) => m.messageId == messageId);
    if (idx == -1) return;
    final updatedList = List<ChannelChatMessage>.from(current);
    updatedList[idx] = updatedList[idx].copyWith(
      timestamp: DateTime.fromMillisecondsSinceEpoch(timestampMs),
      signature: signature,
      publicKey: publicKey,
    );
    final updated = Map.of(state);
    updated[key] = updatedList;
    state = updated;
  }

  /// Edit a channel message.
  Future<void> editMessage(String serverId, String channelId,
      String messageId, String newText) async {
    await network_api.editChannelMessage(
      serverId: serverId,
      channelId: channelId,
      messageId: messageId,
      newText: newText,
    );
  }

  /// Apply an edit to an in-memory message (from network event or own edit).
  /// Updates signature + publicKey alongside text so the Message Proof dialog
  /// verifies against the edit's own signature, not the original's.
  void applyEdit(String serverId, String channelId, String messageId,
      String newText, int editedAtMs,
      {String? signature, String? publicKey}) {
    final key = _key(serverId, channelId);
    final current = state[key];
    if (current == null) return;

    final editedAt = DateTime.fromMillisecondsSinceEpoch(editedAtMs);
    final idx = current.indexWhere((m) => m.messageId == messageId);
    if (idx == -1) return;

    final updatedList = List<ChannelChatMessage>.from(current);
    updatedList[idx] = updatedList[idx].copyWith(
      text: newText,
      editedAt: editedAt,
      signature: signature,
      publicKey: publicKey,
    );
    final updated = Map.of(state);
    updated[key] = updatedList;
    state = updated;
  }

  /// Attach (or clear) a link preview on a channel message we already sent
  /// (issue #45). Rethrows; the compose panes swallow it, since a late card
  /// that never lands is cosmetic.
  Future<void> attachLinkPreview(String serverId, String channelId,
      String messageId, network_api.LinkPreviewRef? preview) async {
    await network_api.attachChannelLinkPreview(
      serverId: serverId,
      channelId: channelId,
      messageId: messageId,
      preview: preview,
    );
  }

  /// Apply a late link preview to an in-memory message. Never touches
  /// `editedAt` — see the DM twin in [ChatNotifier.applyLinkPreview].
  void applyLinkPreview(String serverId, String channelId, String messageId,
      network_api.LinkPreviewRef? preview) {
    final key = _key(serverId, channelId);
    final current = state[key];
    if (current == null) return;

    final idx = current.indexWhere((m) => m.messageId == messageId);
    if (idx == -1) return;
    if (current[idx].linkPreview == preview) return;

    final updatedList = List<ChannelChatMessage>.from(current);
    updatedList[idx] = updatedList[idx].copyWith(
      linkPreview: preview,
      clearLinkPreview: preview == null,
    );
    final updated = Map.of(state);
    updated[key] = updatedList;
    state = updated;
  }

  /// Delete (hide) a channel message.
  Future<void> deleteMessage(String serverId, String channelId,
      String messageId) async {
    final unsent = ref.read(unsentFilesProvider.notifier);
    if (unsent.has(messageId)) return unsent.discard(messageId);
    await network_api.deleteChannelMessage(
      serverId: serverId,
      channelId: channelId,
      messageId: messageId,
    );
  }

  /// Remove a message from in-memory state (from network event or own deletion).
  void applyDelete(String serverId, String channelId, String messageId,
      int deletedAtMs) {
    ref.read(deletedMessagesProvider.notifier).markDeleted(messageId);
    final key = _key(serverId, channelId);
    // A held arrival deleted before the window returns to the live end stays gone.
    _held[key]?.removeWhere((h) => h.message.messageId == messageId);
    final current = state[key];
    if (current == null) return;

    final updatedList =
        current.where((m) => m.messageId != messageId).toList();
    if (updatedList.length == current.length) return; // Not found.

    final updated = Map.of(state);
    updated[key] = updatedList;
    state = updated;
  }

  /// Add an emoji reaction to a channel message. A person keeps their three
  /// latest reactions on a post: a fourth replaces their oldest, which the core
  /// takes away and reports as removed.
  Future<void> addReaction(String serverId, String channelId,
      String messageId, String emoji) async {
    await network_api.addChannelReaction(
      serverId: serverId,
      channelId: channelId,
      messageId: messageId,
      emoji: emoji,
    );
  }

  /// Remove an emoji reaction from a channel message.
  Future<void> removeReaction(String serverId, String channelId,
      String messageId, String emoji) async {
    await network_api.removeChannelReaction(
      serverId: serverId,
      channelId: channelId,
      messageId: messageId,
      emoji: emoji,
    );
  }

  /// Apply an incoming reaction add to in-memory state.
  void applyAddReaction(String serverId, String channelId,
      String messageId, String emoji, String reactorPeerId) {
    final key = _key(serverId, channelId);
    final current = state[key];
    if (current == null) return;

    final idx = current.indexWhere((m) => m.messageId == messageId);
    if (idx == -1) return;

    final msg = current[idx];
    final reactions = Map<String, List<String>>.from(
        msg.reactions.map((k, v) => MapEntry(k, List<String>.from(v))));
    final reactors = reactions[emoji] ?? [];
    if (reactors.contains(reactorPeerId)) return;
    reactions[emoji] = [...reactors, reactorPeerId];

    final updatedList = List<ChannelChatMessage>.from(current);
    updatedList[idx] = msg.copyWith(reactions: reactions);
    final updated = Map.of(state);
    updated[key] = updatedList;
    state = updated;
  }

  /// Apply an incoming reaction removal to in-memory state.
  void applyRemoveReaction(String serverId, String channelId,
      String messageId, String emoji, String reactorPeerId) {
    final key = _key(serverId, channelId);
    final current = state[key];
    if (current == null) return;

    final idx = current.indexWhere((m) => m.messageId == messageId);
    if (idx == -1) return;

    final msg = current[idx];
    final reactions = Map<String, List<String>>.from(
        msg.reactions.map((k, v) => MapEntry(k, List<String>.from(v))));
    final reactors = reactions[emoji];
    if (reactors == null) return;
    reactors.remove(reactorPeerId);
    if (reactors.isEmpty) {
      reactions.remove(emoji);
    } else {
      reactions[emoji] = reactors;
    }

    final updatedList = List<ChannelChatMessage>.from(current);
    updatedList[idx] = msg.copyWith(reactions: reactions);
    final updated = Map.of(state);
    updated[key] = updatedList;
    state = updated;
  }

  /// Rows a pane holds of one channel when it opens, and the most a live merge keeps.
  static const firstLoad = 200;

  /// Rows one scroll-up (or scroll-back-down) page reads from this device.
  static const pageSize = 100;

  /// Rows a pane keeps around what is on screen once scrolling stops.
  static const softCap = 1000;

  /// Rows no paging grows past, trimmed or not: a fling that never stops still ends here.
  static const hardCap = 2000;

  /// Arrivals held while the pane's newest rows are let go (see [ChannelWindow.detached]).
  static const heldCap = 200;

  /// How far behind a later post of its sender a late one still goes above it. A burst
  /// waits under a minute in the node (`frame_hold.rs`); a file that took longer would
  /// land above the screen with nobody told.
  static const lateWithin = Duration(minutes: 2);

  /// A time later than every row's.
  static const _afterAll = 1 << 53;

  /// Rows one merge read asks for at a time (the most a local page serves).
  static const _mergePage = 500;

  final Map<String, List<_Held>> _held = {};
  final Map<String, int> _openPanes = {};

  /// Channels whose last read from the database left rows above the ones in memory.
  final Set<String> _moreAbove = {};

  void _noteAbove(String key, bool more) =>
      more ? _moreAbove.add(key) : _moreAbove.remove(key);

  final Map<String, List<String? Function()>> _readers = {};

  /// The last window generation handed out. Process-wide and only ever rising, so a
  /// page or merge started under an earlier window never lands on a later one, even
  /// one that started again from nothing after a cache clear or a pane close.
  int _seq = 0;

  /// The last prune heard, and the one heard last of each channel: a read begun before
  /// a prune of its channel may hold rows the prune took, so it reads again.
  int _pruneSeq = 0;
  final Map<String, int> _prunedAt = {};

  /// The same for a late post refused.
  final Map<String, int> _refusedAt = {};

  bool _prunedSince(String key, int mark) => (_prunedAt[key] ?? 0) > mark;

  bool _refusedSince(String key, int mark) => (_refusedAt[key] ?? 0) > mark;

  /// Whether a read that may reach above the rows in memory must be made again: it can
  /// lack a late post refused meanwhile.
  bool _changedSince(String key, int mark) =>
      _prunedSince(key, mark) || _refusedSince(key, mark);

  /// The most rows one by-id read takes (the store's `BY_ID_MAX`).
  static const _byIdMax = 64;

  ChannelWindow _window(String key) =>
      ref.read(channelWindowProvider)[key] ?? const ChannelWindow();

  void _setWindow(String key, ChannelWindow window) =>
      ref.read(channelWindowProvider.notifier).put(key, window);

  /// The channel's window, given its own generation first if it has none yet.
  ChannelWindow _ensureWindow(String key) {
    final window = ref.read(channelWindowProvider)[key];
    if (window != null) return window;
    final fresh = ChannelWindow(resetSeq: ++_seq);
    _setWindow(key, fresh);
    return fresh;
  }

  /// A pane showing this channel opened; while any is open, a sync's cache clear keeps
  /// its rows (it is merged instead), so reading far back is not thrown to the newest.
  /// [reader] names the row the pane has on screen, which a merge keeps in memory.
  void paneOpened(String serverId, String channelId,
      {String? Function()? reader}) {
    final key = _key(serverId, channelId);
    _openPanes[key] = (_openPanes[key] ?? 0) + 1;
    if (reader != null) _readers.putIfAbsent(key, () => []).add(reader);
    ref.read(channelPeekProvider.notifier).paneOpened(serverId, channelId);
  }

  /// The last pane of a channel closed: the rows read far back are let go. Safe from
  /// `dispose`, where provider state may not change.
  void paneClosed(String serverId, String channelId,
      {String? Function()? reader}) {
    final key = _key(serverId, channelId);
    final readers = _readers[key];
    if (readers != null) {
      readers.remove(reader);
      if (readers.isEmpty) _readers.remove(key);
    }
    final left = (_openPanes[key] ?? 1) - 1;
    // Its peek goes with the last pane (deferred: this may run in `dispose`).
    Future.microtask(() {
      try {
        ref.read(channelPeekProvider.notifier).paneClosed(serverId, channelId);
      } on StateError {
        // The container went with the pane: nothing to forget.
      }
    });
    if (left > 0) {
      _openPanes[key] = left;
      return;
    }
    _openPanes.remove(key);
    _sweptFileIds.remove(key);
    Future.microtask(() {
      if (_openPanes.containsKey(key)) return;
      try {
        _letGo(key);
      } on StateError {
        // The whole container went with the pane (app teardown): nothing to free.
      }
    });
  }

  void _letGo(String key) {
    final list = state[key];
    final window = _window(key);
    _held.remove(key);
    // A new generation even when the rows stay: a page still in flight lands nowhere.
    if (list != null || ref.read(channelWindowProvider).containsKey(key)) {
      _setWindow(key, ChannelWindow(resetSeq: ++_seq));
    }
    if (list == null || (!window.detached && list.length <= firstLoad)) return;
    final updated = Map.of(state);
    if (window.detached) {
      updated.remove(key);
    } else {
      updated[key] = _withoutOldest(list, list.length - firstLoad);
    }
    state = updated;
  }

  /// The newest message of a channel this device has shown, for "mark as read": the
  /// bottom row, or while the window let its newest rows go, the newest arrival held
  /// meanwhile or else the newest row it let go. Never the bottom of a window far back.
  String? latestIdOf(String serverId, String channelId) {
    final key = _key(serverId, channelId);
    final window = _window(key);
    if (window.detached) {
      final held = _held[key] ?? const <_Held>[];
      for (var i = held.length - 1; i >= 0; i--) {
        final id = held[i].message.messageId;
        if (id != null) return id;
      }
      return window.liveEndId;
    }
    final list = state[key];
    return list == null || list.isEmpty ? null : list.last.messageId;
  }

  /// When this user's last post in a channel began as far as this device knows: own
  /// rows in memory, and the newest own post past the bottom of a window that let it go
  /// (slow mode counts from it, and an album is one post).
  DateTime? newestOwnAt(String serverId, String channelId) {
    final key = _key(serverId, channelId);
    final at = _laterOwn(_window(key).ownPastEndMs, state[key] ?? const []);
    return at == null ? null : DateTime.fromMillisecondsSinceEpoch(at);
  }

  /// The later of [own] and the start of the newest own post in [rows], in ms. What was
  /// not sent starts no slow mode.
  int? _laterOwn(int? own, Iterable<ChannelChatMessage> rows) {
    final unsent = ref.read(unsentFilesProvider);
    final at = newestPostStart([
      for (final m in rows)
        if (m.isMe && !unsent.containsKey(m.messageId))
          (at: m.timestamp, albumId: m.albumId),
    ])?.millisecondsSinceEpoch;
    return own == null || (at != null && at > own) ? at : own;
  }

  /// The id of the row a pane has on screen, if one says.
  String? _readerRow(String key) {
    for (final reader in _readers[key] ?? const <String? Function()>[]) {
      final id = reader();
      if (id != null) return id;
    }
    return null;
  }

  /// Channels of [serverId] some pane shows now.
  List<String> openChannelsOf(String serverId) => [
        for (final key in _openPanes.keys)
          if (key.startsWith('$serverId:')) key.substring(serverId.length + 1),
      ];

  /// The newest post of a channel in memory that was sent, which is what a read
  /// marker may name.
  String? newestSentId(String serverId, String channelId) {
    final unsent = ref.read(unsentFilesProvider);
    final rows =
        state[_key(serverId, channelId)] ?? const <ChannelChatMessage>[];
    for (final m in rows.reversed) {
      if (m.messageId != null && !unsent.containsKey(m.messageId)) {
        return m.messageId;
      }
    }
    return null;
  }

  /// [rows] (oldest first) with our files that were not sent to this channel, which
  /// no store holds, put where their time belongs: those from [from] on and before
  /// [before], less the ones in [held].
  List<ChannelChatMessage> _withUnsent(
      String serverId, String channelId, List<ChannelChatMessage> rows,
      {DateTime? from,
      DateTime? before,
      List<ChannelChatMessage> held = const []}) {
    final ids = {for (final m in held) m.messageId};
    final me = ref.read(identityProvider).peerId ?? '';
    return withUnsent(
        rows,
        [
          for (final f in ref.read(unsentFilesProvider).values)
            if (f.serverId == serverId &&
                f.channelId == channelId &&
                !ids.contains(f.messageId) &&
                (from == null || !f.at.isBefore(from)) &&
                (before == null || f.at.isBefore(before)))
              _unsentRow(f, me),
        ],
        idOf: (m) => m.messageId,
        atOf: (m) => m.timestamp);
  }

  static ChannelChatMessage _unsentRow(UnsentFile f, String me) =>
      ChannelChatMessage(
        senderId: me,
        text: f.text,
        isMe: true,
        timestamp: f.at,
        messageId: f.messageId,
        albumId: f.albumId,
        fileAttachment: f.attachment,
      );

  /// Whether [m] is the card of a file of ours that has no post ([hasNoPost]).
  bool _isCardOnly(ChannelChatMessage m) =>
      hasNoPost(ref.read(unsentFilesProvider), m.messageId, m.fileAttachment);

  bool _isOnItsWay(ChannelChatMessage m) =>
      isOnItsWay(ref.read(unsentFilesProvider), m.messageId, m.fileAttachment);

  static List<ChannelChatMessage> _joined(
          List<ChannelChatMessage> rows, Iterable<ChannelChatMessage> cards) =>
      withUnsent(rows, cards,
          idOf: (m) => m.messageId, atOf: (m) => m.timestamp);

  List<ChannelChatMessage> _withoutOldest(
          List<ChannelChatMessage> rows, int n) =>
      withoutOldest(rows, n, atOf: (m) => m.timestamp, keeps: _isOnItsWay);

  /// Redraws the card in memory as [file] and puts it where a restart will: a
  /// sent row's time is the node's, later than the card's own.
  void placeUnsent(UnsentFile file) {
    final key = _key(file.serverId!, file.channelId!);
    final rows = state[key] ?? const <ChannelChatMessage>[];
    final others = [
      for (final m in rows)
        if (m.messageId != file.messageId) m,
    ];
    if (others.length == rows.length) return;
    final me = ref.read(identityProvider).peerId ?? '';
    state = {
      ...state,
      key: _joined(others, [_unsentRow(file, me)]),
    };
  }

  /// The unsent files of [channels] were read after their rows: they join the
  /// ones already in memory. A window far back takes them on its way down.
  void showUnsent(Set<(String, String)> channels) {
    final updated = Map.of(state);
    for (final (serverId, channelId) in channels) {
      final key = _key(serverId, channelId);
      final rows = state[key];
      if (rows == null || rows.isEmpty) {
        // With nothing in memory, only an open channel has a pane to show it.
        if (!_openPanes.containsKey(key)) continue;
      } else if (_window(key).detached) {
        continue;
      }
      updated[key] = _withUnsent(serverId, channelId, rows ?? const [],
          from: rows == null ||
                  rows.length < firstLoad ||
                  _window(key).olderDone
              ? null
              : _oldestPost(rows)?.timestamp);
    }
    state = updated;
  }

  /// Load history for a channel from SQLCipher.
  /// Also requests a background sync from connected peers.
  /// False when the local read failed, so the pane can offer a retry.
  ///
  /// [reopen] is a pane opening: a full newest page then drops rows older than it that
  /// an earlier scroll-up left in memory, so every open starts at [firstLoad] rows.
  /// Without it (a file landed) a pane reading far back keeps its rows untouched.
  Future<bool> loadHistory(String serverId, String channelId,
      {bool reopen = false, bool sync = true}) async {
    // Conference chat is RAM-only: nothing in the DB, no sync to request —
    // whatever is in memory IS the meeting's chat.
    if (serverId.startsWith('conf:')) return true;
    // .catchError, not try/catch: fire-and-forget — an async rejection (e.g.
    // "Node is not running" at startup) would escape a sync try/catch.
    if (sync) {
      network_api.requestChannelSync(
          serverId: serverId, channelId: channelId).catchError((_) {});
    }

    final key = _key(serverId, channelId);
    if (!reopen && _window(key).detached) return true;
    ref.read(unsentFilesProvider.notifier).ensureLoaded().catchError((_) {});
    final mark = _pruneSeq;
    try {
      final stored =
          await ref.read(storageServiceProvider).loadChannelMessages(
                serverId: serverId,
                channelId: channelId,
                limit: firstLoad,
              );
      final window = _window(key);
      if (!reopen && window.detached) return true;
      final messages = await _hydrate(stored);
      if (_changedSince(key, mark)) {
        return await loadHistory(serverId, channelId, reopen: reopen, sync: false);
      }
      // DB is the source of truth, but preserve in-memory messages not yet in the
      // snapshot: a message arriving mid-load, and optimistic in-flight sends.
      final existing = [
        ...state[key] ?? const <ChannelChatMessage>[],
        if (reopen) ...?_held[key]?.map((h) => h.message),
      ];
      final loadedIds = messages
          .where((m) => m.messageId != null)
          .map((m) => m.messageId!)
          .toSet();
      final full = reopen && stored.length >= firstLoad && messages.isNotEmpty;
      final floor = full ? messages.first.timestamp : null;
      final unsent = ref.read(unsentFilesProvider);
      final carryOver = existing
          .where((m) =>
              m.messageId != null &&
              loadedIds.add(m.messageId!) &&
              (floor == null ||
                  _isOnItsWay(m) ||
                  !m.timestamp.isBefore(floor)) &&
              !unsent.containsKey(m.messageId))
          .toList();
      if (reopen) {
        // A new generation: a page still in flight for the old window lands nowhere.
        _held.remove(key);
        _setWindow(key, ChannelWindow(resetSeq: ++_seq));
      }
      if (stored.isEmpty &&
          _withUnsent(serverId, channelId, const []).isEmpty) {
        return true;
      }
      // STABLE sort (index tie-break): same-millisecond messages must not
      // shuffle on reload — see _stableSortByTimestamp.
      final sent = _stableSortByTimestamp([
        ...messages,
        for (final m in carryOver)
          if (!_isOnItsWay(m)) m,
      ]);
      // Our unsent files older than every row in memory come with the page they
      // belong to: at the top now, a scroll-up would page from them past
      // everything between. A file still on its way stays wherever its time puts
      // it: until its post is stored only memory knows it.
      final merged = _joined(
          _withUnsent(serverId, channelId, sent,
              from: stored.length < firstLoad || messages.isEmpty
                  ? null
                  : sent.first.timestamp),
          carryOver.where(_isOnItsWay));
      _noteAbove(key, stored.length >= firstLoad);
      final updated = Map.of(state);
      updated[key] = merged;
      state = updated;
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load channel history: $e');
      return false;
    }
    return true;
  }

  /// The reactions of [messageIds], by message id then emoji; none on a failed read.
  static Future<Map<String, Map<String, List<String>>>> _reactionsOf(
      List<String> messageIds) async {
    final reactionsMap = <String, Map<String, List<String>>>{};
    if (messageIds.isEmpty) return reactionsMap;
    try {
      final storedReactions =
          await storage_api.loadReactions(messageIds: messageIds);
      for (final r in storedReactions) {
        reactionsMap
            .putIfAbsent(r.messageId, () => {})
            .putIfAbsent(r.emoji, () => [])
            .add(r.peerId);
      }
    } catch (_) {}
    return reactionsMap;
  }

  /// Rows read from the DB, with their reactions ([reactions] when already read),
  /// files and reply targets.
  Future<List<ChannelChatMessage>> _hydrate(
      List<storage_api.StoredChannelMessage> stored,
      {Map<String, Map<String, List<String>>>? reactions}) async {
    if (stored.isEmpty) return const [];
    final messageIds = stored
        .where((m) => m.messageId != null)
        .map((m) => m.messageId!)
        .toList();
    ref
        .read(deletedMessagesProvider.notifier)
        .resolveReplyTargets(stored.map((m) => m.replyToMid), messageIds)
        .catchError((_) {});

    final reactionsMap = reactions ?? await _reactionsOf(messageIds);

    final fileIds =
        stored.where((m) => m.fileId != null).map((m) => m.fileId!).toSet();
    final fileMap = <String, FileAttachment>{};
    for (final fid in fileIds) {
      try {
        final file = await _fileOf(fid);
        if (file != null) fileMap[fid] = file;
      } catch (_) {}
    }

    return [
      for (final m in stored)
        ChannelChatMessage(
          senderId: m.senderId,
          text: m.text,
          isMe: m.isMine,
          timestamp: DateTime.fromMillisecondsSinceEpoch(m.timestamp),
          signature: m.signature,
          publicKey: m.publicKey,
          messageId: m.messageId,
          editedAt: m.editedAt != null
              ? DateTime.fromMillisecondsSinceEpoch(m.editedAt!)
              : null,
          replyToMid: m.replyToMid,
          reactions: m.messageId != null ? reactionsMap[m.messageId] : null,
          fileAttachment: m.fileId != null ? fileMap[m.fileId] : null,
          linkPreview: m.linkPreview,
          albumId: m.albumId,
        ),
    ];
  }

  /// The card of [fileId] as it is stored; null when there is none.
  static Future<FileAttachment?> _fileOf(String fileId) async {
    final info = await storage_api.getFileMetadata(fileId: fileId);
    if (info == null) return null;
    return FileAttachment(
      fileId: info.fileId,
      fileName: info.fileName,
      fileExt: info.fileExt,
      mimeType: info.mimeType,
      sizeBytes: info.sizeBytes.toInt(),
      isImage: info.isImage,
      width: info.width?.toInt(),
      height: info.height?.toInt(),
      totalChunks: info.chunkCount,
      chunksReceived: info.chunksReceived,
      isComplete: info.completedAt != null,
      diskPath: info.diskPath,
      videoThumb: info.videoThumb,
      expiredAt: info.expiredAt?.toInt(),
      evictedAt: info.evictedAt?.toInt(),
      thumbB64: info.thumbB64,
    );
  }

  /// Reads the card of the post [messageId] in memory again. [loadHistory] reads
  /// only the newest rows, and a post scrolled up to is above them.
  Future<void> refreshFile(String serverId, String channelId, String messageId,
      String fileId) async {
    final key = _key(serverId, channelId);
    bool isIt(ChannelChatMessage m) => m.messageId == messageId;
    if (!(state[key]?.any(isIt) ?? false)) return;
    final file = await _fileOf(fileId);
    final rows = state[key];
    if (file == null || rows == null) return;
    // See [ChatNotifier.refreshFile].
    bool standsApart(ChannelChatMessage m) =>
        _isOnItsWay(m) && _isAbove(key, rows, m.timestamp);
    state = {
      ...state,
      key: [
        for (final m in rows)
          isIt(m) && !standsApart(m) ? m.copyWith(fileAttachment: file) : m,
      ],
    };
  }

  /// [page] without the rows [held] already has: by message id, and an id-less row by
  /// its sender, time and text.
  static List<ChannelChatMessage> _fresh(
      List<ChannelChatMessage> page, List<ChannelChatMessage> held) {
    final ids = {for (final m in held) if (m.messageId != null) m.messageId!};
    final out = <ChannelChatMessage>[];
    for (final m in page) {
      if (m.messageId != null) {
        if (ids.add(m.messageId!)) out.add(m);
      } else if (!held.any((h) =>
          h.messageId == null &&
          h.senderId == m.senderId &&
          h.timestamp == m.timestamp &&
          h.text == m.text)) {
        out.add(m);
      }
    }
    return out;
  }

  /// Reads the page of this device's rows just older than the oldest one in memory and
  /// puts it on top (scrolling up). Returns how many rows it added. At the end of the
  /// local rows it marks the window [ChannelWindow.olderDone] and calls
  /// [onLocalHistoryTop] once. Refuses past [hardCap].
  Future<int> loadOlder(String serverId, String channelId) async {
    if (serverId.startsWith('conf:')) return 0;
    final key = _key(serverId, channelId);
    final list = state[key] ?? const <ChannelChatMessage>[];
    if (list.isEmpty) return 0;
    final window = _ensureWindow(key);
    if (window.olderDone || window.loadingOlder || list.length >= hardCap) {
      return 0;
    }
    final cursor = _topOf(list);
    _setWindow(key, window.copyWith(loadingOlder: true));
    final mark = _pruneSeq;
    var added = 0;
    var done = false;
    var again = false;
    try {
      final stored =
          await ref.read(storageServiceProvider).loadChannelMessagesBefore(
                serverId: serverId,
                channelId: channelId,
                beforeTs: cursor?.timestamp.millisecondsSinceEpoch ?? _afterAll,
                beforeMid: cursor?.messageId,
                limit: pageSize,
              );
      final page = await _hydrate(stored);
      final now = _window(key);
      if (now.resetSeq != window.resetSeq || state[key] == null) return 0;
      final current = state[key]!;
      // A merge or trim moved the top meanwhile: the page no longer joins it.
      if (!_sameRow(_topOf(current), cursor)) return 0;
      again = _changedSince(key, mark);
      final fresh = again
          ? const <ChannelChatMessage>[]
          : _fresh(page, [
              for (final m in current)
                if (!_isOnItsWay(m)) m,
            ]);
      done = !again && (stored.length < pageSize || fresh.isEmpty);
      final rows = again
          ? fresh
          : _withUnsent(serverId, channelId, fresh,
              from: done || page.isEmpty ? null : page.first.timestamp,
              before: cursor?.timestamp,
              held: current);
      added = rows.length;
      if (rows.isNotEmpty) {
        final landed = {for (final m in fresh) ?m.messageId};
        // The cards that stood above the cursor take their place in the page.
        final cards = [
          for (final m in current)
            if (_isCardOnly(m) &&
                (cursor == null || m.timestamp.isBefore(cursor.timestamp)))
              m,
        ];
        final updated = Map.of(state);
        updated[key] = _joined([
          ...rows,
          for (final m in current)
            if (!cards.contains(m) && !landed.contains(m.messageId)) m,
        ], cards);
        state = updated;
      }
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load older channel messages: $e');
    } finally {
      final now = _window(key);
      if (now.resetSeq == window.resetSeq) {
        _setWindow(
            key,
            now.copyWith(
              loadingOlder: false,
              olderDone: done || now.olderDone,
              topReached: now.topReached + (done ? 1 : 0),
            ));
      }
    }
    if (again) return loadOlder(serverId, channelId);
    if (done) {
      final rows = state[key] ?? const <ChannelChatMessage>[];
      final oldest = _topOf(rows);
      onLocalHistoryTop(serverId, channelId,
          oldestTs: oldest?.timestamp.millisecondsSinceEpoch,
          oldestMid: oldest?.messageId);
    }
    return added;
  }

  /// THE hook for history beyond this device (HISTORY_SYNC_PLAN §4): called once each
  /// time scrolling reaches the oldest row this device holds of a channel, and again
  /// only after something re-arms it (a reset, a trim of the oldest rows, a sync merge).
  /// Local paging sends nothing; the hole fill (T2) and the peek (T5) start here.
  void onLocalHistoryTop(String serverId, String channelId,
      {required int? oldestTs, required String? oldestMid}) {
    // The node asks the page below its hole now, once per hole page (it dedups).
    network_api
        .requestOlderChannelHistory(serverId: serverId, channelId: channelId)
        .catchError((_) {});
  }

  /// Reads the page of this device's rows just newer than the newest one in memory and
  /// appends it (scrolling back down after [trim] let the newest rows go). A short page
  /// is the live end: the window joins it again, with any own post not yet stored held
  /// meanwhile, and the window is merged once by range (a late arrival from a sender
  /// whose clock is behind sits below the cursor, inside the window, where no forward
  /// page reaches it). Refuses past [hardCap].
  Future<int> loadNewer(String serverId, String channelId) async {
    final key = _key(serverId, channelId);
    final window = _window(key);
    final list = state[key] ?? const <ChannelChatMessage>[];
    if (!window.detached || window.loadingNewer || list.isEmpty) return 0;
    if (list.length >= hardCap) return 0;
    final cursor = _newestPost(list);
    if (cursor == null) {
      // No row to read on from: the newest rows are the way back.
      await resetToNewest(serverId, channelId);
      return 0;
    }
    _setWindow(key, window.copyWith(loadingNewer: true));
    final mark = _pruneSeq;
    var added = 0;
    var live = false;
    var again = false;
    try {
      final stored =
          await ref.read(storageServiceProvider).loadChannelMessagesAfter(
                serverId: serverId,
                channelId: channelId,
                afterTs: cursor.timestamp.millisecondsSinceEpoch,
                afterMid: cursor.messageId,
                limit: pageSize,
              );
      final page = await _hydrate(stored);
      final now = _window(key);
      if (now.resetSeq != window.resetSeq || state[key] == null) return 0;
      final current = state[key]!;
      // A merge or trim moved the bottom meanwhile: the page no longer joins it.
      if (!_sameRow(_newestPost(current), cursor)) return 0;
      again = _prunedSince(key, mark);
      live = !again && stored.length < pageSize;
      final fresh = again ? const <ChannelChatMessage>[] : _fresh(page, current);
      // Stored arrivals come with the forward pages (and a deleted one does not); only
      // an own post the node has not stored yet is carried over.
      final held = live
          ? _fresh([
              for (final h in _held[key] ?? const <_Held>[])
                if (!h.persisted) h.message,
            ], [...current, ...fresh])
          : const <ChannelChatMessage>[];
      final rows = again
          ? fresh
          : _withUnsent(serverId, channelId, [...fresh, ...held],
              from: cursor.timestamp,
              before: live || page.isEmpty ? null : page.last.timestamp,
              held: current);
      added = rows.length;
      if (added > 0) {
        final updated = Map.of(state);
        updated[key] = [...current, ...rows];
        state = updated;
      }
      if (live) _held.remove(key);
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load newer channel messages: $e');
    } finally {
      final now = _window(key);
      if (now.resetSeq == window.resetSeq) {
        _setWindow(
            key,
            live
                ? now.copyWith(
                    loadingNewer: false, detached: false, clearPastEnd: true)
                : now.copyWith(loadingNewer: false));
      }
    }
    if (live) mergeFromDb(serverId, channelId).catchError((_) {});
    if (again) return loadNewer(serverId, channelId);
    return added;
  }

  /// Keeps only rows [start] to [end] of a channel in memory (a pane trimming what
  /// scrolled far out of view). Letting the newest rows go detaches the window from
  /// the live end; letting the oldest go re-arms scrolling up.
  void trim(String serverId, String channelId, int start, int end) {
    final key = _key(serverId, channelId);
    final list = state[key];
    if (list == null) return;
    start = start.clamp(0, list.length);
    end = end.clamp(start, list.length);
    if (start == 0 && end == list.length) return;
    final window = _window(key);
    _setWindow(
        key,
        _pastEnd(window, list, list.sublist(end)).copyWith(
          olderDone: window.olderDone && start == 0,
        ));
    if (start > 0) _moreAbove.add(key);
    final updated = Map.of(state);
    updated[key] = _withoutOldest(list.sublist(0, end), start);
    state = updated;
  }

  /// [window] once [cut] (the newest rows of [list]) is let go: detached, remembering
  /// the newest row and when the newest own post began.
  ChannelWindow _pastEnd(ChannelWindow window,
      List<ChannelChatMessage> list, List<ChannelChatMessage> cut) {
    if (cut.isEmpty) return window;
    return window.copyWith(
      detached: true,
      // Already detached: the live end was let go earlier and is remembered then.
      liveEndId: window.detached ? window.liveEndId : list.last.messageId,
      // Read from the whole list: an album's first file may stay above the cut.
      ownPastEndMs: _laterOwn(window.ownPastEndMs, list),
    );
  }

  /// Back to the newest rows (the jump to the newest, or an own send while reading far
  /// back): [ChannelWindow.resetSeq] moves, and the panes jump to the bottom on it.
  Future<void> resetToNewest(String serverId, String channelId) {
    // The stretch a peek showed is far from the newest rows: peeked again when reached.
    ref.read(channelPeekProvider.notifier).drop(serverId, channelId);
    return loadHistory(serverId, channelId, reopen: true, sync: false);
  }

  /// Moves the window to the rows around [messageId] when this device keeps it but the
  /// pane does not hold it in memory (a pin, a search hit, a reply's target): the row
  /// and a page each side, detached from the live end unless the page after reaches it.
  /// False when this device does not keep that row. Reads this device only.
  Future<bool> jumpTo(String serverId, String channelId, String messageId) async {
    if (serverId.startsWith('conf:')) return false;
    final key = _key(serverId, channelId);
    if ((state[key] ?? const <ChannelChatMessage>[]).any((m) => m.messageId == messageId)) return true;
    final window = _ensureWindow(key);
    final storage = ref.read(storageServiceProvider);
    final mark = _pruneSeq;
    try {
      final found = await storage.loadChannelMessagesByIds(
          serverId: serverId, channelId: channelId, messageIds: [messageId]);
      if (found.isEmpty) return false;
      final ts = found.first.timestamp;
      final before = await storage.loadChannelMessagesBefore(
          serverId: serverId, channelId: channelId, beforeTs: ts, beforeMid: messageId, limit: pageSize);
      final after = await storage.loadChannelMessagesAfter(
          serverId: serverId, channelId: channelId, afterTs: ts, afterMid: messageId, limit: pageSize);
      final rows = await _hydrate([...before, ...found, ...after]);
      if (_changedSince(key, mark)) return await jumpTo(serverId, channelId, messageId);
      final now = _window(key);
      // A reset or another jump meanwhile wins.
      if (now.resetSeq != window.resetSeq || now.loadingOlder || now.loadingNewer) return false;
      final list = state[key] ?? const <ChannelChatMessage>[];
      final live = after.length < pageSize;
      _setWindow(
          key,
          live
              ? now.copyWith(olderDone: false, detached: false, clearPastEnd: true)
              : _pastEnd(now, list, list).copyWith(olderDone: false, detached: true));
      // At the live end, an own post the node has not stored yet is carried over.
      final held = live
          ? _fresh([
              for (final h in _held[key] ?? const <_Held>[])
                if (!h.persisted) h.message,
            ], rows)
          : const <ChannelChatMessage>[];
      if (live) _held.remove(key);
      _noteAbove(key, before.length >= pageSize);
      final updated = Map.of(state);
      updated[key] = _withUnsent(serverId, channelId, [...rows, ...held],
          from: before.length < pageSize ? null : rows.first.timestamp,
          before: live ? null : rows.last.timestamp);
      state = updated;
      if (live) mergeFromDb(serverId, channelId).catchError((_) {});
      return true;
    } catch (e) {
      debugPrint('[HOLLOW] Failed to jump to a channel message: $e');
      return false;
    }
  }

  /// The pinned posts of a channel this device keeps, as the pin vouches for them (Rust
  /// judges), ready to show, and the pinned ids it keeps that are not the pin; null when
  /// the read fails.
  Future<PinnedRead?> pinnedRows(String serverId, String channelId) async {
    if (serverId.startsWith('conf:')) return null;
    try {
      final held = await ref.read(storageServiceProvider).loadPinnedMessages(serverId: serverId, channelId: channelId);
      return (rows: await _hydrate(held.rows), notShown: held.notShown.toSet());
    } catch (e) {
      debugPrint('[HOLLOW] Failed to read pinned messages: $e');
      return null;
    }
  }

  /// Moves the window to the oldest rows this device keeps of a channel (a jump to a
  /// pinned post past the window starts its island above them): scrolling down from
  /// the island then meets the saved rows with no gap.
  Future<bool> jumpToOldest(String serverId, String channelId) async {
    if (serverId.startsWith('conf:')) return false;
    final key = _key(serverId, channelId);
    final window = _ensureWindow(key);
    if (window.olderDone) return true;
    final mark = _pruneSeq;
    try {
      final stored = await ref.read(storageServiceProvider).loadChannelMessagesAfter(
          serverId: serverId, channelId: channelId, afterTs: -(1 << 53), afterMid: null, limit: pageSize);
      final rows = await _hydrate(stored);
      if (_changedSince(key, mark)) return await jumpToOldest(serverId, channelId);
      final now = _window(key);
      if (now.resetSeq != window.resetSeq || now.loadingOlder || now.loadingNewer) return false;
      final list = state[key] ?? const <ChannelChatMessage>[];
      final live = stored.length < pageSize;
      _setWindow(
          key,
          (live ? now.copyWith(detached: false, clearPastEnd: true) : _pastEnd(now, list, list).copyWith(detached: true))
              .copyWith(olderDone: true));
      final held = live
          ? _fresh([
              for (final h in _held[key] ?? const <_Held>[])
                if (!h.persisted) h.message,
            ], rows)
          : const <ChannelChatMessage>[];
      if (live) _held.remove(key);
      final updated = Map.of(state);
      updated[key] = _withUnsent(serverId, channelId, [...rows, ...held],
          before: live || rows.isEmpty ? null : rows.last.timestamp);
      state = updated;
      return true;
    } catch (e) {
      debugPrint('[HOLLOW] Failed to jump to the oldest channel messages: $e');
      return false;
    }
  }

  /// Reload reactions from DB for the current in-memory messages.
  /// Does NOT trigger a sync request — safe to call from sync completion.
  Future<void> reloadReactions(String serverId, String channelId) async {
    final key = _key(serverId, channelId);
    final messages = state[key];
    if (messages == null || messages.isEmpty) return;

    final messageIds = messages
        .where((m) => m.messageId != null)
        .map((m) => m.messageId!)
        .toList();
    if (messageIds.isEmpty) return;
    final mark = _pruneSeq;

    try {
      final storedReactions =
          await storage_api.loadReactions(messageIds: messageIds);
      // Written over the rows as they were: a prune meanwhile would put its rows back.
      if (_prunedSince(key, mark)) return await reloadReactions(serverId, channelId);
      Map<String, Map<String, List<String>>> reactionsMap = {};
      for (final r in storedReactions) {
        reactionsMap
            .putIfAbsent(r.messageId, () => {})
            .putIfAbsent(r.emoji, () => [])
            .add(r.peerId);
      }

      final updated = Map.of(state);
      updated[key] = messages
          .map((m) => m.copyWith(
                reactions: m.messageId != null
                    ? reactionsMap[m.messageId]
                    : null,
              ))
          .toList();
      state = updated;
    } catch (_) {}
  }

  /// Merge DB contents with in-memory messages for a channel (a sync completed).
  /// Unlike loadHistory(), this preserves live-delivered messages that
  /// arrived between sync completion and this reload — preventing data loss.
  ///
  /// It merges by RANGE: it re-reads the rows between the window's oldest row and its
  /// bottom (the live end, or the bottom row of a window that let its newest rows go),
  /// working out from the row a pane has on screen, so a hole fill landing inside the
  /// window shows where it belongs. Only rows not already in memory are hydrated. Past
  /// [hardCap] it keeps the rows around that row: the far end is let go. It re-arms
  /// scrolling up, since a fill may have landed rows above.
  Future<void> mergeFromDb(String serverId, String channelId) async {
    if (serverId.startsWith('conf:')) return;
    final key = _key(serverId, channelId);
    try {
      // A trim or a page moving the window mid-read reads again (bounded).
      for (var attempt = 0; attempt < 3; attempt++) {
        if (await _mergeOnce(serverId, channelId, key)) return;
      }
    } catch (e) {
      debugPrint('[HOLLOW] Failed to merge channel history: $e');
    }
  }

  /// One range merge; false when the window moved under it and it must read again.
  Future<bool> _mergeOnce(String serverId, String channelId, String key) async {
    final storage = ref.read(storageServiceProvider);
    final window = _ensureWindow(key);
    final mark = _pruneSeq;
    final list = state[key] ?? const <ChannelChatMessage>[];
    bool isPost(ChannelChatMessage m) => m.messageId != null && !_isCardOnly(m);
    final known = list.where(isPost).toList();
    if (known.isEmpty) {
      final stored = await storage.loadChannelMessages(
          serverId: serverId, channelId: channelId, limit: firstLoad);
      final rows = await _hydrate(stored);
      final now = _window(key);
      if (now.resetSeq != window.resetSeq) return true;
      if (_changedSince(key, mark)) return false;
      final ids = {for (final m in rows) if (m.messageId != null) m.messageId!};
      final deleted = ref.read(deletedMessagesProvider);
      final liveOnly = (state[key] ?? const <ChannelChatMessage>[]).where((m) =>
          m.messageId != null &&
          !ids.contains(m.messageId) &&
          !deleted.contains(m.messageId));
      final merged = _stableSortByTimestamp([...rows, ...liveOnly]);
      if (merged.isEmpty) return true;
      _noteAbove(key, stored.length >= firstLoad);
      state = {...state, key: merged};
      return true;
    }

    final top = _oldestPost(known)!;
    final bottom = _newestPost(known)!;
    final topTs = top.timestamp.millisecondsSinceEpoch;
    final bottomTs = bottom.timestamp.millisecondsSinceEpoch;
    final readerId = _readerRow(key);
    final atNewest = readerId == null ||
        readerId == bottom.messageId ||
        readerId == list.last.messageId;
    final readerAt = known.indexWhere((m) => m.messageId == readerId);
    // A row on screen that is not in memory is a peeked one, above the top.
    final peeking = readerAt < 0 && !atNewest;
    final anchor = readerAt >= 0
        ? known[readerAt]
        : peeking
            ? top
            : bottom;

    // Up from the row on screen to the window's top, at most half the hard cap.
    var above = <storage_api.StoredChannelMessage>[];
    var reachedTop = _sameRow(anchor, top);
    String? cursorMid = anchor.messageId;
    var cursorTs = anchor.timestamp.millisecondsSinceEpoch;
    while (!reachedTop && above.length < hardCap ~/ 2) {
      final page = await storage.loadChannelMessagesBefore(
          serverId: serverId,
          channelId: channelId,
          beforeTs: cursorTs,
          beforeMid: cursorMid,
          limit: _mergePage);
      var keep = page;
      final at = page.indexWhere((s) => s.messageId == top.messageId);
      if (at >= 0) {
        keep = page.sublist(at);
        reachedTop = true;
      } else {
        final inside = page.indexWhere((s) => s.timestamp >= topTs);
        if (inside != 0) {
          keep = inside < 0 ? const [] : page.sublist(inside);
          reachedTop = true;
        }
      }
      if (page.length < _mergePage) reachedTop = true;
      above = [...keep, ...above];
      if (page.isEmpty) break;
      cursorMid = page.first.messageId;
      cursorTs = page.first.timestamp;
    }
    if (above.length > hardCap ~/ 2) {
      above = above.sublist(above.length - hardCap ~/ 2);
      reachedTop = false;
    }

    // Down from it to the bottom: the live end, or a detached window's bottom row.
    final budget = hardCap - above.length - 1;
    var below = <storage_api.StoredChannelMessage>[];
    var reachedEnd = window.detached && _sameRow(anchor, bottom);
    cursorMid = anchor.messageId;
    cursorTs = anchor.timestamp.millisecondsSinceEpoch;
    while (!reachedEnd && below.length < budget) {
      final page = await storage.loadChannelMessagesAfter(
          serverId: serverId,
          channelId: channelId,
          afterTs: cursorTs,
          afterMid: cursorMid,
          limit: _mergePage);
      var keep = page;
      if (window.detached) {
        final at = page.indexWhere((s) => s.messageId == bottom.messageId);
        if (at >= 0) {
          keep = page.sublist(0, at + 1);
          reachedEnd = true;
        } else {
          final past = page.indexWhere((s) => s.timestamp > bottomTs);
          if (past >= 0) {
            keep = page.sublist(0, past);
            reachedEnd = true;
          }
        }
      }
      if (page.length < _mergePage) reachedEnd = true;
      below = [...below, ...keep];
      if (page.isEmpty) break;
      cursorMid = page.last.messageId;
      cursorTs = page.last.timestamp;
    }
    if (below.length > budget) {
      below = below.sublist(0, budget);
      reachedEnd = false;
    }
    if (!reachedEnd && !window.detached && atNewest) {
      // More landed than a window holds. Someone at the newest row goes on to the
      // newest there is now; what lies between is read by scrolling up.
      if (_window(key).resetSeq == window.resetSeq) {
        await loadHistory(serverId, channelId, reopen: true, sync: false);
      }
      return true;
    }
    // Someone further up keeps their place, so the window ends at the last row read.
    final newest = reachedEnd || window.detached
        ? const <storage_api.StoredChannelMessage>[]
        : await storage.loadChannelMessages(
            serverId: serverId, channelId: channelId, limit: 1);

    // Rows a sync landed above the window are left to scrolling up, but a late post is
    // judged by whether there are any.
    final more = !reachedTop ||
        (await storage.loadChannelMessagesBefore(
                serverId: serverId,
                channelId: channelId,
                beforeTs: topTs,
                beforeMid: top.messageId,
                limit: 1))
            .isNotEmpty;

    final read = [...above, ...below];
    final ramAtRead = {for (final m in known) m.messageId!: m};
    final readIds = {for (final s in read) if (s.messageId != null) s.messageId!};
    final reactions = await _reactionsOf(readIds.toList());
    final unseen = [
      for (final s in read)
        if (s.messageId == null || !ramAtRead.containsKey(s.messageId)) s,
    ];
    final hydrated = await _hydrate(unseen, reactions: reactions);

    // Written against the window as it is NOW: a reset drops this merge; a trim, a
    // page on top, a detach or a prune moved the range, so it reads again.
    final now = _window(key);
    final current = state[key];
    if (now.resetSeq != window.resetSeq ||
        current == null ||
        !ref.read(channelWindowProvider).containsKey(key)) {
      return true;
    }
    final currentKnown = current.where(isPost).toList();
    if (_prunedSince(key, mark) ||
        currentKnown.isEmpty ||
        !_sameRow(_oldestPost(currentKnown), top) ||
        now.detached != window.detached) {
      return false;
    }

    final deleted = ref.read(deletedMessagesProvider);
    final rows = <ChannelChatMessage>[];
    var next = 0;
    for (final s in read) {
      final id = s.messageId;
      final ram = id == null ? null : ramAtRead[id];
      final row =
          ram != null ? _refreshed(ram, s, reactions) : hydrated[next++];
      if (id != null && deleted.contains(id)) continue;
      rows.add(row);
    }
    final firstTs = read.isEmpty ? null : read.first.timestamp;
    final lastTs = read.isEmpty ? null : read.last.timestamp;
    final liveOnly = <ChannelChatMessage>[];
    final cut = <ChannelChatMessage>[];
    for (final m in current) {
      final id = m.messageId;
      if (id == null || readIds.contains(id) || deleted.contains(id)) continue;
      final ms = m.timestamp.millisecondsSinceEpoch;
      if (!reachedTop && firstTs != null && ms < firstTs && !_isOnItsWay(m)) {
        continue;
      }
      if (!reachedEnd && lastTs != null && ms > lastTs) {
        cut.add(m);
        continue;
      }
      liveOnly.add(m);
    }
    // Stable sort by timestamp; same-millisecond messages keep their DB order.
    final merged = _stableSortByTimestamp([...rows, ...liveOnly]);
    // A late post refused meanwhile stands above the top, so this range does not lack it.
    _noteAbove(key, more || _refusedSince(key, mark));
    // The peeked rows show only while the oldest saved one is in memory, so with
    // nothing new above it their reader stays past the top.
    final pastTop = now.olderDone && peeking && !_moreAbove.contains(key);
    var nextWindow = now.copyWith(olderDone: pastTop);
    if (cut.isNotEmpty) {
      nextWindow = _pastEnd(nextWindow, current, cut);
      // An own post the node has not stored yet must come back at the live end.
      for (final m in cut) {
        if (m.isMe) _hold(key, m, persisted: false);
      }
    }
    if (newest.isNotEmpty) {
      nextWindow = nextWindow.copyWith(
          detached: true, liveEndId: newest.last.messageId);
    }
    _setWindow(key, nextWindow);
    if (merged.length != current.length ||
        [for (var i = 0; i < merged.length; i++) identical(merged[i], current[i])]
            .contains(false)) {
      state = {...state, key: merged};
    }
    if (pastTop) {
      onLocalHistoryTop(serverId, channelId,
          oldestTs: topTs, oldestMid: top.messageId);
    }
    return true;
  }

  /// [m] (in memory) with what the DB row [s] says now; [m] itself when nothing moved,
  /// so an unchanged row is not rebuilt. Files stay as memory has them.
  static ChannelChatMessage _refreshed(ChannelChatMessage m,
      storage_api.StoredChannelMessage s,
      Map<String, Map<String, List<String>>> reactions) {
    final r = reactions[m.messageId] ?? const <String, List<String>>{};
    final ts = DateTime.fromMillisecondsSinceEpoch(s.timestamp);
    final editedAt = s.editedAt == null
        ? null
        : DateTime.fromMillisecondsSinceEpoch(s.editedAt!);
    if (m.text == s.text &&
        m.timestamp == ts &&
        m.editedAt == editedAt &&
        m.signature == s.signature &&
        m.linkPreview == s.linkPreview &&
        _sameReactions(m.reactions, r)) {
      return m;
    }
    return m.copyWith(
      text: s.text,
      timestamp: ts,
      editedAt: editedAt,
      signature: s.signature,
      publicKey: s.publicKey,
      linkPreview: s.linkPreview,
      clearLinkPreview: s.linkPreview == null,
      reactions: r,
    );
  }

  static bool _sameReactions(
      Map<String, List<String>> a, Map<String, List<String>> b) {
    if (a.length != b.length) return false;
    for (final e in a.entries) {
      final other = b[e.key];
      if (other == null || !listEquals(e.value, other)) return false;
    }
    return true;
  }

  /// The oldest post of [list] by time, which is where the rows in memory end: never a
  /// card without a post ([hasNoPost]).
  ChannelChatMessage? _oldestPost(List<ChannelChatMessage> list) =>
      _endOf(list, (m, best) => m.timestamp.isBefore(best.timestamp));

  /// The oldest post of a channel in memory.
  ChannelChatMessage? oldestPostOf(String serverId, String channelId) =>
      _oldestPost(state[_key(serverId, channelId)] ?? const []);

  /// The row of [list] a page up is read from; null when they are all cards without a
  /// post, and the page is then the newest one.
  ChannelChatMessage? _topOf(List<ChannelChatMessage> list) =>
      _oldestPost(list) ?? list.where((m) => !_isCardOnly(m)).firstOrNull;

  /// The newest post of [list] by time (the cursor of a page down): a live arrival from
  /// a clock behind may sit after it in arrival order.
  ChannelChatMessage? _newestPost(List<ChannelChatMessage> list) =>
      _endOf(list, (m, best) => !m.timestamp.isBefore(best.timestamp));

  ChannelChatMessage? _endOf(List<ChannelChatMessage> list,
      bool Function(ChannelChatMessage m, ChannelChatMessage best) isPast) {
    ChannelChatMessage? best;
    for (final m in list) {
      if (best != null && !isPast(m, best)) continue;
      if (m.messageId != null && !_isCardOnly(m)) best = m;
    }
    return best;
  }

  static bool _sameRow(ChannelChatMessage? a, ChannelChatMessage? b) =>
      a?.messageId != null ? a?.messageId == b?.messageId : identical(a, b);

  /// A prune deleted this channel's rows dated [fromMs]..[toMs] from the database: they
  /// leave memory too. A channel no pane shows reads the database again when next shown;
  /// a shown one keeps the reader where they are, and when the prune left rows inside the
  /// span ([whole] false) only the rows the database no longer holds go. A peek past the
  /// oldest saved row no longer meets the rows kept.
  void dropPruned(String serverId, String channelId, int fromMs, int toMs,
      {required bool whole}) {
    final key = _key(serverId, channelId);
    _prunedAt[key] = ++_pruneSeq;
    ref
        .read(unsentFilesProvider.notifier)
        .dropSpan(serverId, channelId, fromMs, toMs)
        .catchError((_) {});
    bool inSpan(ChannelChatMessage m) {
      final at = m.timestamp.millisecondsSinceEpoch;
      return at >= fromMs && at <= toMs;
    }

    if (!_openPanes.containsKey(key)) {
      _forget(serverId, key);
      return;
    }
    final list = state[key] ?? const <ChannelChatMessage>[];
    final top = _oldestPost(list);
    if (top == null || fromMs <= top.timestamp.millisecondsSinceEpoch) {
      ref
          .read(channelPeekProvider.notifier)
          .savedTopPruned(serverId, channelId, readerId: _readerRow(key));
    }
    if (whole) {
      _leave(serverId, channelId, key, inSpan);
    } else {
      _recheck(serverId, channelId, key, inSpan);
    }
  }

  /// A channel no pane shows: its rows and window go, read again when next shown.
  void _forget(String serverId, String key) {
    _held.remove(key);
    if (!state.containsKey(key)) return;
    final updated = Map.of(state)..remove(key);
    ref.read(channelWindowProvider.notifier).retainOnly(updated.keys.toSet(),
        prefix: '$serverId:');
    state = updated;
  }

  /// The [gone] rows of a shown channel leave memory; the rest stay where they are.
  void _leave(String serverId, String channelId, String key,
      bool Function(ChannelChatMessage) gone) {
    _held[key]?.removeWhere((h) => gone(h.message));
    final list = state[key];
    if (list == null) return;
    final kept = [for (final m in list) if (!gone(m)) m];
    if (kept.length == list.length) return;
    state = Map.of(state)..[key] = kept;
    // Nothing left where the reader was: back to the newest rows.
    if (kept.isEmpty) loadHistory(serverId, channelId, reopen: true, sync: false);
  }

  /// A prune that left rows inside its span: the rows of the span in memory that the
  /// database no longer holds go. A failed read starts again at the newest rows.
  Future<void> _recheck(String serverId, String channelId, String key,
      bool Function(ChannelChatMessage) inSpan) async {
    final ids = <String>{
      for (final m in [
        ...?state[key],
        ...?_held[key]?.map((h) => h.message),
      ])
        if (m.messageId != null && inSpan(m)) m.messageId!,
    }.toList();
    if (ids.isEmpty) return;
    final held = <String>{};
    try {
      for (var i = 0; i < ids.length; i += _byIdMax) {
        final end = i + _byIdMax < ids.length ? i + _byIdMax : ids.length;
        final found = await ref.read(storageServiceProvider).loadChannelMessagesByIds(
            serverId: serverId, channelId: channelId, messageIds: ids.sublist(i, end));
        held.addAll(found.map((s) => s.messageId).whereType<String>());
      }
    } catch (e) {
      debugPrint('[HOLLOW] Failed to read the pruned span: $e');
      if (_openPanes.containsKey(key)) {
        await loadHistory(serverId, channelId, reopen: true, sync: false);
      }
      return;
    }
    final gone = ids.toSet().difference(held);
    if (gone.isEmpty) return;
    if (!_openPanes.containsKey(key)) {
      _forget(serverId, key);
      return;
    }
    _leave(serverId, channelId, key,
        (m) => m.messageId != null && gone.contains(m.messageId));
  }

  /// Clear cached messages for a server (forces reload from DB on next view).
  /// [keepOpen] keeps the channels a pane shows (a sync's refresh merges those).
  void clearServerCache(String serverId, {bool keepOpen = false}) {
    final updated = Map.of(state);
    updated.removeWhere((key, _) =>
        key.startsWith('$serverId:') && !(keepOpen && _openPanes.containsKey(key)));
    _held.removeWhere((key, _) => !updated.containsKey(key));
    ref.read(channelWindowProvider.notifier).retainOnly(updated.keys.toSet(),
        prefix: '$serverId:');
    state = updated;
  }

  /// Add a file message optimistically (sender side).
  void addFileMessage(
    String serverId,
    String channelId,
    String messageId,
    String fileName,
    int sizeBytes,
    String ext,
    bool isImage,
    String localPath, {
    String text = '',
    String? albumId,
  }) {
    final localPeerId = ref.read(identityProvider).peerId ?? '';
    _addMessage(
      serverId,
      channelId,
      ChannelChatMessage(
        senderId: localPeerId,
        text: text,
        isMe: true,
        messageId: messageId,
        albumId: albumId,
        fileAttachment: FileAttachment(
          fileId: messageId,
          fileName: fileName,
          fileExt: ext,
          mimeType: 'application/octet-stream',
          sizeBytes: sizeBytes,
          isImage: isImage,
          totalChunks: 0,
          isComplete: true,
          diskPath: localPath,
        ),
      ),
    );
  }

  void _addMessage(
      String serverId, String channelId, ChannelChatMessage message,
      {bool persisted = false}) {
    final key = _key(serverId, channelId);
    final current = state[key] ?? <ChannelChatMessage>[];
    final id = message.messageId;
    if (id != null && current.any((m) => m.messageId == id)) return;
    if (_window(key).detached) {
      _hold(key, message, persisted: persisted);
      // The sender sees their post: back to the newest rows, which it joins.
      if (!persisted) resetToNewest(serverId, channelId).catchError((_) {});
      return;
    }
    // A channel no pane shows keeps the old bound; an open one, what paging may hold.
    final cap = _openPanes.containsKey(key) ? hardCap : firstLoad;
    final past = current.length + 1 - cap;
    if (past > 0) _moreAbove.add(key);
    final rows = [...past > 0 ? _withoutOldest(current, past) : current];
    rows.insert(persisted ? _placeOf(rows, message) : rows.length, message);
    state = {...state, key: rows};
  }

  /// Where a received [message] goes in [rows]: at the end, as it arrived, unless later
  /// posts of its sender got here first (a catch-up overtook a burst). Only one person's
  /// stamps decide that, as two people's clocks may differ; it then goes by time among
  /// the posts of others just above theirs, where a reload puts it.
  static int _placeOf(
      List<ChannelChatMessage> rows, ChannelChatMessage message) {
    bool isLater(ChannelChatMessage m) =>
        m.timestamp.isAfter(message.timestamp);
    int? place;
    for (var i = rows.length - 1; i >= 0; i--) {
      final m = rows[i];
      if (m.senderId != message.senderId) continue;
      if (!isLater(m) ||
          m.timestamp.difference(message.timestamp) > lateWithin) {
        break;
      }
      place = i;
    }
    if (place == null) return rows.length;
    while (place! > 0 &&
        rows[place - 1].senderId != message.senderId &&
        isLater(rows[place - 1])) {
      place--;
    }
    return place;
  }

  /// An arrival while the window is away from the live end, kept for when it returns.
  /// Rows the node already stored come back with the next forward page anyway, so past
  /// [heldCap] those go first; an own post not yet stored is never dropped.
  void _hold(String key, ChannelChatMessage message, {required bool persisted}) {
    final held = _held.putIfAbsent(key, () => <_Held>[]);
    final id = message.messageId;
    if (id != null && held.any((h) => h.message.messageId == id)) return;
    held.add(_Held(message, persisted: persisted));
    while (held.length > heldCap) {
      final stored = held.indexWhere((h) => h.persisted);
      if (stored < 0) break;
      held.removeAt(stored);
    }
  }

  /// The files the sweep asked for since a channel was opened, by its key: each once a
  /// visit, so nothing is asked in a loop, and one nobody answered for is asked for
  /// again when the channel is next opened.
  final Map<String, Set<String>> _sweptFileIds = {};

  /// Who was online whenever the sweep asked for a file, by its id. One that ended
  /// "gone" is asked for again only once somebody else is there (#223).
  final Map<String, Set<String>> _askedAmong = {};

  /// Most files one [requestVisibleFiles] asks for.
  static const maxFilesPerSweep = 64;

  /// Asks for the missing files of the rows on screen, [firstVisible] to [lastVisible]
  /// of [messages] (the rows as drawn), and of the rows just around them. An album is
  /// one post: on screen it brings every photo [albums] folded into its row, the ones
  /// behind "+N" too, while beside the screen it brings only the row's own.
  ///
  /// True when it stopped at [maxFilesPerSweep], so the caller sweeps again.
  Future<bool> requestVisibleFiles(
      String serverId, String channelId,
      List<ChannelChatMessage> messages,
      int firstVisible, int lastVisible,
      {AlbumCollapse<ChannelChatMessage>? albums}) async {
    // A pane left drawn in a hidden or minimized window is not looked at.
    bool onScreen() => ref
        .read(channelsOnScreenProvider)
        .contains((serverId: serverId, channelId: channelId));
    if (messages.isEmpty || !onScreen()) return false;
    // The viewport sweep IS the auto-download for channel files (a push into a
    // channel not on screen keeps only its card), so it pulls only what the
    // server's setting takes (#41): nothing when off, nothing over the limit.
    // VOICE NOTES stay exempt, so the per-file loop still pulls those.
    final limitMb = effectiveAutoDownloadMbRead(ref, 'server:$serverId');
    final start = (firstVisible - 15).clamp(0, messages.length - 1);
    final end = (lastVisible + 15).clamp(0, messages.length - 1);
    // Candidates come from THIS server's online members (master-keyed) —
    // never unrelated global peers, who don't hold channel files at all.
    final onlineMembers = ref.read(onlineMembersProvider(serverId));
    if (onlineMembers.isEmpty) return false;
    final links = ref.read(deviceLinkProvider);
    final myMaster = ref.read(identityProvider).peerId;
    // Rust's `use_vault_only`: from six members on, only pictures and voice
    // notes are kept whole by anyone outside a restricted channel.
    final members =
        ref.read(serverMembersProvider(serverId)).valueOrNull?.length ?? 0;
    final vaults = members >= 6 &&
        ref.read(channelInfoProvider((serverId: serverId, channelId: channelId)))?.usesSubgroup != true;

    final swept = _sweptFileIds.putIfAbsent(_key(serverId, channelId), () => {});
    final transfers = ref.read(fileTransferProvider.notifier);
    var asked = 0;
    for (final msg in [
      for (var i = firstVisible; i <= lastVisible; i++)
        ...albums?.itemsFor(messages[i].messageId) ?? [messages[i]],
      for (var i = start; i < firstVisible; i++) messages[i],
      for (var i = lastVisible + 1; i <= end; i++) messages[i],
    ]) {
      final att = msg.fileAttachment;
      if (att == null || !viewportSweepWants(att)) continue;
      if (att.isExpired || transfers.isStopped(att.fileId)) continue;
      // The name alone would let a sender label any bytes `voice_x.ogg` and have a
      // gated client pull them. The wire header's `voice` flag is not surfaced to
      // Dart yet, so name, extension and size carry the whole test here.
      if (!sweepTakes(
        limitMb: limitMb,
        sizeBytes: att.sizeBytes,
        vaulted: vaults && !att.isImage,
        voiceNote: isGenuineVoiceNote(
          voice: true,
          name: att.fileName,
          ext: att.fileExt,
          sizeBytes: att.sizeBytes,
        ),
      )) {
        continue;
      }
      if (swept.contains(att.fileId)) continue;
      final transfer = ref.read(fileTransferProvider)[att.fileId];
      if (transfer != null && (transfer.isDownloading || transfer.isComplete)) continue;

      // Prefer the SENDER (most likely holder) when online, else any other online
      // member (sorted for determinism). ONE request only: Rust reroutes a failed
      // target, and parallel streams would poison the single FileHeader AES key.
      final senderMaster = links.identityOf(msg.senderId);
      final others = onlineMembers
          .where((m) => m != senderMaster && m != myMaster)
          .toList()
        ..sort();
      final candidates = [
        if (onlineMembers.contains(senderMaster)) senderMaster,
        ...others,
      ];
      if (candidates.isEmpty) continue; // no throttle — a later pass retries
      final among = _askedAmong[att.fileId];
      if (transfer?.availability?.state == FileAvailabilityState.gone &&
          among != null &&
          among.containsAll(candidates)) {
        continue;
      }
      if (asked == maxFilesPerSweep) return true;
      // Each ask is a wait, in which the person may have gone elsewhere.
      if (!onScreen()) return false;
      asked++;
      swept.add(att.fileId);
      (_askedAmong[att.fileId] ??= {}).addAll(candidates);
      // A push declined off screen pinned the card: lift it so this pull's
      // progress shows, as every manual Download does.
      transfers.clearDeclined(att.fileId);
      for (final peerId in candidates) {
        try {
          await network_api.requestFileFromPeer(
              fileId: att.fileId, peerId: peerId, chunks: [], explicit: false);
          break;
        } catch (_) {}
      }
    }
    return false;
  }
}

/// Sort by timestamp with the ORIGINAL index as tie-break — a stable sort.
/// `List.sort` is unstable: messages sharing a millisecond (fast spam) would
/// otherwise swap randomly on every history merge.
List<ChannelChatMessage> _stableSortByTimestamp(List<ChannelChatMessage> list) {
  final entries = list.asMap().entries.toList()
    ..sort((a, b) {
      final c = a.value.timestamp.compareTo(b.value.timestamp);
      return c != 0 ? c : a.key.compareTo(b.key);
    });
  return [for (final e in entries) e.value];
}


/// Whether the viewport sweep may ask for [att] at all: not while its bytes are
/// here, and never for bytes the media budget took, which only a tap brings back
/// (Rust drops a sweep's ask for them too).
bool viewportSweepWants(FileAttachment att) =>
    !att.isComplete && att.diskPath == null && !att.isEvicted;

/// Whether the channel viewport sweep pulls a file of [sizeBytes] under a
/// server auto-download limit of [limitMb] (0 = off). Voice notes are exempt.
///
/// Never a [vaulted] file: it comes from its shards, on a press, and only its
/// sender holds it whole.
bool sweepTakes({
  required int limitMb,
  required int sizeBytes,
  required bool voiceNote,
  bool vaulted = false,
}) =>
    voiceNote ||
    (!vaulted && limitMb > 0 && sizeBytes <= limitMb * 1024 * 1024);

final channelChatProvider = NotifierProvider<ChannelChatNotifier,
    Map<String, List<ChannelChatMessage>>>(ChannelChatNotifier.new);

/// An arrival held while a channel's window is away from the live end.
class _Held {
  final ChannelChatMessage message;

  /// Stored by the node before it reached Dart, so a forward page reads it again.
  final bool persisted;

  const _Held(this.message, {required this.persisted});
}

/// Where a channel's rows in memory sit within what this device holds.
@immutable
class ChannelWindow {
  /// The oldest row this device holds is in memory: scrolling up reads nothing more
  /// locally (and [ChannelChatNotifier.onLocalHistoryTop] has run).
  final bool olderDone;

  /// The newest rows were let go while reading far back: the list stops short of the
  /// live end, arrivals are held, and the bottom of the list is not the newest message.
  final bool detached;
  final bool loadingOlder;
  final bool loadingNewer;

  /// Moves on every jump back to the newest rows; panes jump to the bottom on it.
  final int resetSeq;

  /// How many times scrolling reached the top of the local rows.
  final int topReached;

  /// While [detached]: the newest row let go (the live end then), for "mark as read".
  final String? liveEndId;

  /// While [detached]: when the newest own post let go past the bottom began, in ms.
  final int? ownPastEndMs;

  const ChannelWindow({
    this.olderDone = false,
    this.detached = false,
    this.loadingOlder = false,
    this.loadingNewer = false,
    this.resetSeq = 0,
    this.topReached = 0,
    this.liveEndId,
    this.ownPastEndMs,
  });

  /// [clearPastEnd] forgets [liveEndId] and [ownPastEndMs] (the live end is back).
  ChannelWindow copyWith({
    bool? olderDone,
    bool? detached,
    bool? loadingOlder,
    bool? loadingNewer,
    int? resetSeq,
    int? topReached,
    String? liveEndId,
    int? ownPastEndMs,
    bool clearPastEnd = false,
  }) =>
      ChannelWindow(
        olderDone: olderDone ?? this.olderDone,
        detached: detached ?? this.detached,
        loadingOlder: loadingOlder ?? this.loadingOlder,
        loadingNewer: loadingNewer ?? this.loadingNewer,
        resetSeq: resetSeq ?? this.resetSeq,
        topReached: topReached ?? this.topReached,
        liveEndId: clearPastEnd ? null : (liveEndId ?? this.liveEndId),
        ownPastEndMs: clearPastEnd ? null : (ownPastEndMs ?? this.ownPastEndMs),
      );

  @override
  bool operator ==(Object other) =>
      other is ChannelWindow &&
      other.olderDone == olderDone &&
      other.detached == detached &&
      other.loadingOlder == loadingOlder &&
      other.loadingNewer == loadingNewer &&
      other.resetSeq == resetSeq &&
      other.topReached == topReached &&
      other.liveEndId == liveEndId &&
      other.ownPastEndMs == ownPastEndMs;

  @override
  int get hashCode => Object.hash(olderDone, detached, loadingOlder,
      loadingNewer, resetSeq, topReached, liveEndId, ownPastEndMs);
}

class ChannelWindowNotifier extends Notifier<Map<String, ChannelWindow>> {
  @override
  Map<String, ChannelWindow> build() => const {};

  void put(String key, ChannelWindow window) {
    if (state[key] == window) return;
    state = {...state, key: window};
  }

  /// Drops the windows under [prefix] whose channel is no longer in memory.
  void retainOnly(Set<String> keys, {required String prefix}) {
    if (!state.keys.any((k) => k.startsWith(prefix) && !keys.contains(k))) {
      return;
    }
    state = {
      for (final e in state.entries)
        if (!e.key.startsWith(prefix) || keys.contains(e.key)) e.key: e.value,
    };
  }
}

/// Per channel key ("serverId:channelId"), the [ChannelWindow] of its rows in memory.
final channelWindowProvider =
    NotifierProvider<ChannelWindowNotifier, Map<String, ChannelWindow>>(
        ChannelWindowNotifier.new);
