import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/deleted_messages_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/service_providers.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;

/// Where a message that came in stands for whoever has the conversation open.
enum Arrival {
  /// The end of the conversation, or close enough above it to be on screen there.
  atEnd,

  /// Among the rows a reader further up has on screen.
  inSight,

  /// Further up than the screen shows, in memory or not: they have to be told.
  outOfSight,
}

class ChatNotifier extends Notifier<Map<String, List<ChatMessage>>> {
  @override
  Map<String, List<ChatMessage>> build() {
    _toOldest.clear();
    _olderDone.clear();
    _paged.clear();
    return {};
  }

  /// Send a message to a peer; Rust persists it with its own timestamp.
  ///
  /// Returns the generated message id so a caller that sent before its link
  /// preview finished fetching can attach the card afterwards (issue #45).
  Future<String> sendMessage(String peerId, String text,
      {String? replyToMid, network_api.LinkPreviewRef? linkPreview}) async {
    final networkService = ref.read(networkServiceProvider);
    final messageId = networkService.mintDmMessageId(peerId);

    await networkService.sendMessage(
      peerId: peerId,
      text: text,
      messageId: messageId,
      replyToMid: replyToMid,
      linkPreview: linkPreview,
    );

    final now = DateTime.now();
    final msg = ChatMessage(
      text: text,
      isMe: true,
      timestamp: now,
      messageId: messageId,
      replyToMid: replyToMid,
      linkPreview: linkPreview,
    );

    _addMessage(peerId, msg);

    // Being the last to speak clears our own unread state for this DM: otherwise
    // `seen:dm:{peer}` stays pinned before our latest activity and the pill lights.
    ref.read(unreadProvider.notifier).markDmSeen(peerId, messageId, late: false);
    return messageId;
  }

  /// Receive a message from a peer; Rust persists it with the sender's timestamp.
  ///
  /// A late one older than every row in memory with rows between them on disk is
  /// kept out: it is stored and scrolling up reads it in its place. Here it would
  /// stand as the oldest row, and that is where scrolling up goes on from.
  Arrival receiveMessage(String fromPeer, String text, int timestamp,
      String messageId, String replyToMid,
      {network_api.LinkPreviewRef? linkPreview,
      String? signature,
      String? publicKey,
      String? albumId,
      bool isOwn = false}) {
    // Multi-device self fan-out: `isOwn` means this is an echo of a message WE
    // sent from a sibling, so `fromPeer` is the recipient and it must render as
    // OUTGOING. Without this a sibling shows our own message as the friend's.
    final ts = DateTime.fromMillisecondsSinceEpoch(timestamp);
    final msg = ChatMessage(
      text: text,
      isMe: isOwn,
      timestamp: ts,
      messageId: messageId.isNotEmpty ? messageId : null,
      replyToMid: replyToMid.isNotEmpty ? replyToMid : null,
      linkPreview: linkPreview,
      signature: signature,
      publicKey: publicKey,
      albumId: albumId,
    );
    // Dedup by message_id: the same message arrives from loadHistory (the DB, as
    // written by the background push-fetch node) AND as a live event. The loaded
    // copy is authoritative, since it reflects any edit already applied.
    if (msg.messageId != null) {
      final current = state[fromPeer];
      // Its file's header may have brought it from the database first.
      if (current != null &&
          current.any((m) => m.messageId == msg.messageId)) {
        return _arrivalAt(fromPeer, ts);
      }
      if (_isAbove(fromPeer, ts)) {
        _toOldest[fromPeer] = false;
        _olderDone.remove(fromPeer);
        _loads[fromPeer]?.stale = true;
        _loadingOlder[fromPeer]?.stale = true;
        return Arrival.outOfSight;
      }
    }
    final arrival = _arrivalAt(fromPeer, ts);
    _addMessage(fromPeer, msg, inPlace: arrival != Arrival.atEnd);
    return arrival;
  }

  /// A post this young is live, whatever stands below its place: two people who
  /// write at once each get the other's a moment older than their own.
  static const live = Duration(seconds: 10);

  /// How a post of [at] arrives in the open panes of [peerId]. One that belongs
  /// further up, where the reader at the bottom sees it, arrives as any other.
  Arrival _arrivalAt(String peerId, DateTime at) {
    var arrival = Arrival.atEnd;
    if (DateTime.now().difference(at) < live) return arrival;
    for (final MapEntry(key: isAway, value: shows)
        in (_panes[peerId] ?? const {}).entries) {
      switch (shows?.call(at)) {
        case true:
          return isAway() ? Arrival.inSight : Arrival.atEnd;
        case false:
          arrival = Arrival.outOfSight;
        case null:
      }
    }
    return arrival;
  }

  /// Whether the place of a post of [at] is on screen in an open pane of [peerId].
  bool isShown(String peerId, DateTime at) =>
      _panes[peerId]?.values.any((shows) => shows?.call(at) ?? false) ?? false;

  /// Hydrate signature, public key and (critically) timestamp on an existing
  /// in-memory message: the optimistic Dart `DateTime.now()` is replaced with
  /// Rust's exact value that the signature was computed over, or the verifier
  /// rebuilds a different canonical payload on coarse-timer machines.
  void hydrateSignature(String peerId, String messageId, int timestampMs,
      String? signature, String? publicKey) {
    final current = state[peerId];
    if (current == null) return;
    final idx = current.indexWhere((m) => m.messageId == messageId);
    if (idx == -1) return;
    final at = DateTime.fromMillisecondsSinceEpoch(timestampMs);
    final cards = _cardsInPlace(current, {messageId: at});
    final updatedList = [
      for (final m in current)
        if (m.messageId == messageId)
          m.copyWith(timestamp: at, signature: signature, publicKey: publicKey)
        else
          cards[m.messageId] ?? m,
    ];
    final updated = Map.of(state);
    updated[peerId] = updatedList;
    state = updated;
  }

  /// Edit a message we sent.
  Future<void> editMessage(
      String peerId, String messageId, String newText) async {
    await network_api.editDmMessage(
      peerId: peerId,
      messageId: messageId,
      newText: newText,
    );
  }

  /// Apply an edit to an in-memory message (from network event or own edit).
  /// Updates signature + publicKey alongside text so the Message Proof dialog
  /// verifies against the edit's own signature, not the original's.
  void applyEdit(
      String peerId, String messageId, String newText, int editedAtMs,
      {String? signature, String? publicKey}) {
    final current = state[peerId];
    if (current == null) return;

    final editedAt = DateTime.fromMillisecondsSinceEpoch(editedAtMs);
    final idx = current.indexWhere((m) => m.messageId == messageId);
    if (idx == -1) return;

    final updatedList = List<ChatMessage>.from(current);
    updatedList[idx] = updatedList[idx].copyWith(
      text: newText,
      editedAt: editedAt,
      signature: signature,
      publicKey: publicKey,
    );
    final updated = Map.of(state);
    updated[peerId] = updatedList;
    state = updated;
  }

  /// Attach (or clear) a link preview on a DM we already sent (issue #45).
  /// Rethrows so the caller can decide whether a failure is worth surfacing —
  /// a late card that never lands is cosmetic, so the compose panes swallow it.
  Future<void> attachLinkPreview(
      String peerId, String messageId, network_api.LinkPreviewRef? preview) async {
    await network_api.attachDmLinkPreview(
      peerId: peerId,
      messageId: messageId,
      preview: preview,
    );
  }

  /// Apply a late link preview to an in-memory message. Never touches
  /// `editedAt` — a card arriving after the send is not an edit, and the
  /// bubble must not grow an "(edited)" badge because of it.
  void applyLinkPreview(
      String peerId, String messageId, network_api.LinkPreviewRef? preview) {
    final current = state[peerId];
    if (current == null) return;

    final idx = current.indexWhere((m) => m.messageId == messageId);
    if (idx == -1) return;
    // Re-applying the same card (duplicate frame, sibling echo) is a no-op rather
    // than a pointless rebuild; LinkPreviewRef has generated value equality.
    if (current[idx].linkPreview == preview) return;

    final updatedList = List<ChatMessage>.from(current);
    updatedList[idx] = updatedList[idx].copyWith(
      linkPreview: preview,
      clearLinkPreview: preview == null,
    );
    final updated = Map.of(state);
    updated[peerId] = updatedList;
    state = updated;
  }

  /// Delete (hide) a message we sent.
  Future<void> deleteMessage(String peerId, String messageId) async {
    // One that was not sent has no post to delete anywhere, only its card.
    final unsent = ref.read(unsentFilesProvider.notifier);
    if (unsent.has(messageId)) return unsent.discard(messageId);
    final transfers = ref.read(fileTransferProvider.notifier);
    final notSent = transfers.isNotSent(messageId);
    if (notSent || transfers.isPreparing(messageId)) {
      // The same for a large one, and what would send it ends too. One whose
      // post was stored a moment ago is deleted as any is.
      final ended =
          await node_api.storageNodeEndLargeSend(messageId: messageId);
      if (ended ||
          (notSent &&
              !await node_api.storageNodeLargeSendStored(
                  messageId: messageId))) {
        return dropUnsent(peerId, messageId);
      }
      transfers.forgetSend(messageId);
      await PickedCopies.largeSendOver(messageId);
    } else if (transfers.callOff(messageId)) {
      return dropUnsent(peerId, messageId);
    }
    await network_api.deleteDmMessage(
      peerId: peerId,
      messageId: messageId,
    );
  }

  /// Remove a message from in-memory state (from network event or own deletion).
  void applyDelete(String peerId, String messageId, int deletedAtMs) {
    ref.read(deletedMessagesProvider.notifier).markDeleted(messageId);
    ref.read(unreadProvider.notifier).lateDmGone(peerId, messageId);
    final current = state[peerId];
    if (current == null) return;

    final updatedList =
        current.where((m) => m.messageId != messageId).toList();
    if (updatedList.length == current.length) return; // Not found.

    final updated = Map.of(state);
    updated[peerId] = updatedList;
    state = updated;
  }

  /// Add an emoji reaction to a DM message. A person keeps their three latest
  /// reactions on a message: a fourth replaces their oldest, which the core
  /// takes away and reports as removed.
  Future<void> addReaction(
      String peerId, String messageId, String emoji) async {
    await network_api.addDmReaction(
      peerId: peerId,
      messageId: messageId,
      emoji: emoji,
    );
  }

  /// Remove an emoji reaction from a DM message.
  Future<void> removeReaction(
      String peerId, String messageId, String emoji) async {
    await network_api.removeDmReaction(
      peerId: peerId,
      messageId: messageId,
      emoji: emoji,
    );
  }

  /// Apply an incoming reaction add to in-memory state.
  void applyAddReaction(
      String peerId, String messageId, String emoji, String reactorPeerId) {
    final current = state[peerId];
    if (current == null) return;

    final idx = current.indexWhere((m) => m.messageId == messageId);
    if (idx == -1) return;

    final msg = current[idx];
    final reactions = Map<String, List<String>>.from(
        msg.reactions.map((k, v) => MapEntry(k, List<String>.from(v))));
    final reactors = reactions[emoji] ?? [];
    if (reactors.contains(reactorPeerId)) return; // Already reacted.
    reactions[emoji] = [...reactors, reactorPeerId];

    final updatedList = List<ChatMessage>.from(current);
    updatedList[idx] = msg.copyWith(reactions: reactions);
    final updated = Map.of(state);
    updated[peerId] = updatedList;
    state = updated;
  }

  /// Apply an incoming reaction removal to in-memory state.
  void applyRemoveReaction(
      String peerId, String messageId, String emoji, String reactorPeerId) {
    final current = state[peerId];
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

    final updatedList = List<ChatMessage>.from(current);
    updatedList[idx] = msg.copyWith(reactions: reactions);
    final updated = Map.of(state);
    updated[peerId] = updatedList;
    state = updated;
  }

  /// Add a send-failure message (shown as a local system message).
  void addSendFailure(String toPeer, String error) {
    _addMessage(
      toPeer,
      ChatMessage(text: '[Failed to send: $error]', isMe: true),
    );
  }

  /// The rows of our files that were not sent to [peerId], which no store holds,
  /// from [from] on and before [before].
  List<ChatMessage> _unsentRows(String peerId,
          {DateTime? from, DateTime? before}) =>
      [
        for (final f in ref.read(unsentFilesProvider).values)
          if (f.peerId == peerId &&
              (from == null || !f.at.isBefore(from)) &&
              (before == null || f.at.isBefore(before)))
            _unsentRow(f),
      ];

  static ChatMessage _unsentRow(UnsentFile f) => ChatMessage(
        text: f.text,
        isMe: true,
        timestamp: f.at,
        messageId: f.messageId,
        albumId: f.albumId,
        fileAttachment: f.attachment,
      );

  /// Redraws the card in memory as [file] and puts it where a restart will: a
  /// sent row's time is the node's, later than the card's own.
  void placeUnsent(UnsentFile file) {
    final peer = file.peerId!;
    final rows = state[peer] ?? const <ChatMessage>[];
    final others = [
      for (final m in rows)
        if (m.messageId != file.messageId) m,
    ];
    if (others.length == rows.length) return;
    state = {...state, peer: _joined(others, [_unsentRow(file)])};
  }

  static List<ChatMessage> _joined(
          List<ChatMessage> rows, List<ChatMessage> unsent) =>
      withUnsent(rows, unsent,
          idOf: (m) => m.messageId, atOf: (m) => m.timestamp);

  /// The unsent files of [peers] were read after their rows: they join the
  /// conversations already in memory.
  void showUnsent(Set<String> peers) {
    final updated = Map.of(state);
    for (final peer in peers) {
      final rows = state[peer];
      if (rows == null) continue;
      updated[peer] = _joined(
          rows,
          _unsentRows(peer,
              from: rows.length < _maxMessages || _olderDone.contains(peer)
                  ? null
                  : _oldestPost(rows)?.timestamp));
    }
    state = updated;
  }

  /// Whether [m] is the card of a file of ours that has no post ([hasNoPost]).
  bool _isCardOnly(ChatMessage m) =>
      hasNoPost(ref.read(unsentFilesProvider), m.messageId, m.fileAttachment);

  bool _isOnItsWay(ChatMessage m) =>
      isOnItsWay(ref.read(unsentFilesProvider), m.messageId, m.fileAttachment);

  /// Whether [m] is a message sent or received, neither such a card nor a
  /// notice of ours.
  bool _isPost(ChatMessage m) => m.messageId != null && !_isCardOnly(m);

  /// The cards of our files without a post in [rows], by message id, dated so
  /// each stays below the rows of ours it stands below: a post's time ([times],
  /// by message id) is the node's, later than the one its card had, and by time
  /// alone an album's sent photo would pass the files still on their way.
  Map<String, ChatMessage> _cardsInPlace(
      List<ChatMessage> rows, Map<String, DateTime> times) {
    final out = <String, ChatMessage>{};
    DateTime? above;
    for (final m in rows) {
      if (!m.isMe) continue;
      final id = m.messageId;
      var at = times[id] ?? m.timestamp;
      if (id != null && _isCardOnly(m)) {
        if (above != null && at.isBefore(above)) at = above;
        out[id] = at == m.timestamp ? m : m.copyWith(timestamp: at);
      }
      if (above == null || at.isAfter(above)) above = at;
    }
    return out;
  }

  /// The messages of [peerId] in memory that have a post, by id.
  Map<String, ChatMessage> _postsInMemory(String peerId) => {
        for (final m in state[peerId] ?? const <ChatMessage>[])
          if (!_isCardOnly(m)) ?m.messageId: m,
      };

  /// The oldest message of [rows] by time that has a post. Not simply the first
  /// row: an arrival stands where it arrived.
  ChatMessage? _oldestPost(List<ChatMessage> rows) {
    ChatMessage? oldest;
    for (final m in rows) {
      if (oldest != null && !m.timestamp.isBefore(oldest.timestamp)) continue;
      if (m.messageId != null && !_isCardOnly(m)) oldest = m;
    }
    return oldest;
  }

  /// The row of [rows] a page up is read from; null when they are all cards
  /// without a post, and the page is then the newest one.
  ChatMessage? _topOf(List<ChatMessage> rows) =>
      _oldestPost(rows) ?? rows.where((m) => !_isCardOnly(m)).firstOrNull;

  /// Whether a message of [at] lies above the rows of [peerId] in memory, with
  /// others between them that only the database holds.
  bool _isAbove(String peerId, DateTime at) {
    final rows = state[peerId];
    final toOldest = _toOldest[peerId];
    if (rows == null || toOldest == null) return false;
    if (toOldest && rows.length < _capOf(peerId)) return false;
    final oldest = _oldestPost(rows);
    return oldest != null && at.isBefore(oldest.timestamp);
  }

  /// Whether Rust's unread count takes a post of [at] for read, with the conversation read
  /// up to [readTo] (null: the row its marker names, [seen], is gone, or it has none): it
  /// counts from there or from our own newest post, whichever is later.
  bool countsAsRead(String peerId, DateTime at,
      {required bool seen, required DateTime? readTo}) {
    var read = readTo;
    for (final m in state[peerId] ?? const <ChatMessage>[]) {
      if (!m.isMe || !_isPost(m)) continue;
      if (read == null || m.timestamp.isAfter(read)) read = m.timestamp;
    }
    return read == null ? seen : !at.isAfter(read);
  }

  /// Whether the post [messageId] stands above the post [otherId]; null when memory does
  /// not hold both, and only the store knows.
  bool? isOlder(String peerId, String messageId, String otherId) {
    DateTime? at(String id) => state[peerId]
        ?.where((m) => m.messageId == id && _isPost(m))
        .firstOrNull
        ?.timestamp;
    final one = at(messageId), other = at(otherId);
    return one == null || other == null ? null : one.isBefore(other);
  }

  /// The newest message of [peerId] in memory that was sent, which is what a
  /// read marker may name.
  String? newestSentId(String peerId) =>
      _newestSent(state[peerId] ?? const [])?.messageId;

  ChatMessage? _newestSent(List<ChatMessage> rows) {
    final notSent = ref.read(notSentIdsProvider);
    return rows.reversed
        .where((m) => m.messageId != null && !notSent.contains(m.messageId))
        .firstOrNull;
  }

  /// Load chat history from SQLCipher for a peer.
  /// False when the local read failed, so the pane can offer a retry.
  ///
  /// One read at a time, and once more for every call meanwhile: of two side by
  /// side, what landed between them would be in neither. A call is answered by the
  /// first read begun after it, not by the last one: in a burst of files that is
  /// long after the rows are on screen.
  Future<bool> loadHistory(String peerId) {
    _loadingOlder[peerId]?.stale = true;
    final asked = Completer<bool>();
    final running = _loads[peerId];
    if (running != null) {
      running.stale = true;
      running.asked.add(asked);
    } else {
      _runLoads(peerId, _loads[peerId] = _Load()..asked.add(asked));
    }
    return asked.future;
  }

  Future<void> _runLoads(String peerId, _Load load) async {
    do {
      load.stale = false;
      final asked = load.asked;
      load.asked = [];
      final ok = await _readHistory(peerId);
      for (final a in asked) {
        a.complete(ok);
      }
    } while (load.stale);
    _loads.remove(peerId);
  }

  /// THE rule of the rows in memory: no stored row lies between the oldest and the
  /// newest of them unseen, for scrolling up reads on from the oldest. Rows land
  /// anywhere (a long catch-up comes newest first), so each read takes the newest
  /// page and lets the rows above it go, or, for a reader among those, reads that
  /// stretch again down to the oldest one held ([_reachesHeld]). Never throws.
  Future<bool> _readHistory(String peerId) async {
    try {
      final storageService = ref.read(storageServiceProvider);
      ref.read(unsentFilesProvider.notifier).ensureLoaded().catchError((_) {});
      final transfers = ref.read(fileTransferProvider.notifier);
      // Before the rows: a send whose row came after they were read is not over.
      final kept = transfers.keptSends;
      // Before the posts: a send that becomes one in between is then in both,
      // never in neither.
      final large = await _largeSends(peerId);
      final stored = await storageService.loadMessages(
        peerId: peerId,
        limit: _maxMessages,
      );
      final messages = await _toChatMessages(stored);
      final over = large == null
          ? const <String, ChatMessage?>{}
          : await _endedSends(peerId, kept,
              held: {for (final row in large) row.messageId},
              loaded: {for (final m in messages) ?m.messageId});
      var whole = stored.length < _maxMessages;
      while (!_reachesHeld(peerId, messages, whole: whole)) {
        whole = await _readAbove(peerId, messages);
      }
      // Nothing waits from here on: the rows in memory are the ones just judged.
      final older = messages.length - stored.length;
      final above = _rowsToLetGo(peerId, messages, older);
      final full = !whole || above > 0;
      final loadedIds = {for (final m in messages) ?m.messageId};

      // DB is the source of truth, but preserve in-memory messages not yet in the
      // snapshot: a message arriving mid-load, optimistic in-flight sends, and the
      // older rows a scroll-up read.
      final existing = state[peerId] ?? const <ChatMessage>[];
      final inMemory = _postsInMemory(peerId);
      final deleted = ref.read(deletedMessagesProvider);
      final rows = [
        for (final (i, m) in messages.indexed)
          if (i >= above && !deleted.contains(m.messageId))
            i < older ? inMemory[m.messageId] ?? m : m,
      ];
      final unsent = ref.read(unsentFilesProvider);
      final carryOver = [
        for (final m in existing)
          if (m.messageId != null &&
              !loadedIds.contains(m.messageId) &&
              !unsent.containsKey(m.messageId))
            if (!over.containsKey(m.messageId)) m else ?over[m.messageId],
      ];
      // Before the read marker moves: the post of a send that is over may be the
      // newest one.
      over.keys.forEach(transfers.forgetSend);
      rows.length > _maxMessages ? _paged.add(peerId) : _paged.remove(peerId);
      bool stays(ChatMessage m) =>
          !full || rows.isEmpty || !m.timestamp.isBefore(rows.first.timestamp);
      final inPlace = _cardsInPlace(
          existing, {for (final m in rows) ?m.messageId: m.timestamp});
      final cards = <ChatMessage>[];
      for (final row in large ?? const <node_api.LargeSendFfi>[]) {
        if (loadedIds.contains(row.messageId)) continue;
        transfers.restoreSend(row);
        cards.add(_largeCard(row));
      }
      // STABLE sort: List.sort is unstable and timestamps are millisecond
      // wall-clock, so rapid messages share a millisecond and an unstable resort
      // shuffles them. Tie-break by pre-sort index instead.
      final sent = _stableSortByTimestamp([
        ...rows,
        for (final m in carryOver)
          if (!_isOnItsWay(m) && stays(m)) m,
      ]);
      // Our unsent files older than every row in memory come with the page they
      // belong to. A file still on its way stays wherever its time puts it: until
      // its post is stored only memory, or Rust for a large one, knows it. A card
      // in memory stays the one it is.
      final merged = _joined(sent, [
        ..._unsentRows(peerId,
            from: full ? sent.firstOrNull?.timestamp : null),
        for (final m in carryOver)
          if (_isOnItsWay(m)) inPlace[m.messageId] ?? m,
        for (final card in cards)
          if (!carryOver.any((m) => m.messageId == card.messageId)) card,
      ]);
      // Rows may have landed below the oldest one read (the history fill), so a
      // pane at its top may read again.
      _olderDone.remove(peerId);
      _toOldest[peerId] = !full;
      final updated = Map.of(state);
      updated[peerId] = merged;
      state = updated;
      for (final mid in over.keys) {
        unawaited(PickedCopies.largeSendOver(mid));
      }

      // Self-heal the unread pill: if the newest message here is our own there is
      // nothing for US to read below it, so advance the seen-pointer to it.
      final newest = _newestSent(merged);
      if (newest != null && newest.isMe) {
        ref
            .read(unreadProvider.notifier)
            .markDmSeen(peerId, newest.messageId, late: false);
      }
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load history for $peerId: $e');
      return false;
    }
    return true;
  }

  /// Whether a reload keeps the rows of [peerId] above the newest page: someone is
  /// reading up there. With no pane to ask, rows a scroll-up read say so.
  bool _keepsPlace(String peerId) {
    if (!_toOldest.containsKey(peerId)) return false;
    final panes = _panes[peerId];
    return panes == null
        ? _paged.contains(peerId)
        : panes.keys.any((isAway) => isAway());
  }

  /// Whether [rows], the newest ones on this device ([whole]: all there are), need
  /// no more read on top: they reach the oldest row a reload keeps, or [hardCap].
  bool _reachesHeld(String peerId, List<ChatMessage> rows,
      {required bool whole}) {
    if (whole || rows.length >= hardCap || !_keepsPlace(peerId)) return true;
    final oldest = _oldestPost(state[peerId] ?? const []);
    return oldest == null ||
        rows.first.timestamp.isBefore(oldest.timestamp) ||
        rows.any((m) => m.messageId == oldest.messageId);
  }

  /// Puts the page above [rows] on top of them; whether they are then all there are.
  /// A row in memory stands for itself, so only what landed meanwhile costs more than
  /// its place.
  Future<bool> _readAbove(String peerId, List<ChatMessage> rows) async {
    final limit = math.min(_rangePage, hardCap - rows.length);
    final stored = await ref.read(storageServiceProvider).loadMessagesBefore(
          peerId: peerId,
          beforeTs: rows.first.timestamp.millisecondsSinceEpoch,
          beforeMid: rows.first.messageId,
          limit: limit,
        );
    final read = {for (final m in rows) ?m.messageId};
    final inMemory = _postsInMemory(peerId);
    final landed = await _toChatMessages([
      for (final m in stored)
        if (!inMemory.containsKey(m.messageId)) m,
    ]);
    var next = 0;
    final page = [
      for (final m in stored)
        if (inMemory[m.messageId] ?? landed[next++] case final row
            when !read.contains(row.messageId))
          row,
    ];
    rows.insertAll(0, page);
    return stored.length < limit || page.isEmpty;
  }

  /// How many of the first [older] of [rows], which were read above the newest page
  /// for a reader, stand above the oldest row held: a reload adds none up there. All
  /// of them once that reader has left.
  int _rowsToLetGo(String peerId, List<ChatMessage> rows, int older) {
    final oldest = _oldestPost(state[peerId] ?? const []);
    if (oldest == null || !_keepsPlace(peerId)) return older;
    var from = rows.indexWhere((m) => m.messageId == oldest.messageId);
    if (from < 0) {
      from = rows.indexWhere((m) => !m.timestamp.isBefore(oldest.timestamp));
    }
    return from < 0 ? older : math.min(from, older);
  }

  /// Reads the card of the post [messageId] in memory again. [loadHistory] reads
  /// only the newest rows, and a late post or one scrolled up to is above them.
  Future<void> refreshFile(
      String peerId, String messageId, String fileId) async {
    bool isIt(ChatMessage m) => m.messageId == messageId;
    if (!(state[peerId]?.any(isIt) ?? false)) return;
    final file = await _fileOf(fileId);
    final rows = state[peerId];
    if (file == null || rows == null) return;
    // With its file's own id a card counts as a post, which none may do from above
    // the range: scrolling up reads this one in its place.
    bool standsApart(ChatMessage m) =>
        _isOnItsWay(m) && _isAbove(peerId, m.timestamp);
    state = {
      ...state,
      peerId: [
        for (final m in rows)
          isIt(m) && !standsApart(m) ? m.copyWith(fileAttachment: file) : m,
      ],
    };
  }

  /// Our large sends to [peerId] that are over though Rust holds no row for
  /// them ([held]), each with the post that takes its card's place. Null when
  /// the card only goes: the post is among those just [loaded] or above every
  /// row read, or the send was ended with its friend. Only Rust knows whether
  /// a post is stored, since the newest page may not reach it; an error claims
  /// nothing.
  Future<Map<String, ChatMessage?>> _endedSends(
      String peerId, Set<String> kept,
      {required Set<String> held, required Set<String> loaded}) async {
    final transfers = ref.read(fileTransferProvider.notifier);
    final over = <String, ChatMessage?>{};
    for (final mid in transfers.preparingSends) {
      if (transfers.sendPeerOf(mid) != peerId || held.contains(mid)) continue;
      if (loaded.contains(mid)) {
        over[mid] = null;
        continue;
      }
      try {
        if (await node_api.storageNodeLargeSendStored(messageId: mid)) {
          over[mid] = await _postInPlaceOf(peerId, mid);
        } else if (kept.contains(mid)) {
          over[mid] = null;
        }
      } catch (e) {
        debugPrint('[HOLLOW] Failed to look for the post of $mid: $e');
      }
    }
    return over;
  }

  /// The stored post [messageId], when its card stands among the rows read: no
  /// scroll-up reads that stretch again. Null above them, where one will.
  Future<ChatMessage?> _postInPlaceOf(String peerId, String messageId) async {
    final list = state[peerId] ?? const <ChatMessage>[];
    final at = list.indexWhere((m) => m.messageId == messageId);
    if (at < 0 || !list.take(at).any(_isPost)) return null;
    final below = list.skip(at).where(_isPost).firstOrNull;
    if (below == null) return null;
    final stored = await ref.read(storageServiceProvider).loadMessagesBefore(
          peerId: peerId,
          beforeTs: below.timestamp.millisecondsSinceEpoch,
          beforeMid: below.messageId,
          limit: olderPage,
        );
    final post = stored.where((m) => m.messageId == messageId);
    return (await _toChatMessages(post.toList())).firstOrNull;
  }

  /// Rows a scroll-up reads per page.
  static const olderPage = 100;

  /// Rows a reload reads per page above the newest one (the most a local page
  /// serves).
  static const _rangePage = 500;

  /// Rows a conversation keeps in memory once scrolled up: older pages stop here.
  static const hardCap = 2000;

  /// Rows kept once the reader is back within this many of the newest.
  static const softCap = 1000;

  /// A time later than every row's.
  static const _afterAll = 1 << 53;

  /// Conversations whose oldest row on this device is in memory.
  final _olderDone = <String>{};
  final _loadingOlder = <String, _Read>{};

  /// Conversations holding rows a scroll-up read: arrivals keep them.
  final _paged = <String>{};

  /// Conversations whose rows in memory were read from the database: whether the
  /// oldest there is was among them. Absent before [loadHistory], when memory
  /// holds only a preview or whatever arrived.
  final _toOldest = <String, bool>{};

  /// The [loadHistory] under way of a conversation.
  final _loads = <String, _Load>{};

  /// The open panes of a conversation: each says whether its reader is away from
  /// the newest message, and whether the place of a post of some time is on screen.
  final _panes = <String, Map<bool Function(), bool? Function(DateTime at)?>>{};

  /// [shows] answers null for a post that belongs below every row the pane shows.
  void paneOpened(String peerId, bool Function() isAway,
          {bool? Function(DateTime at)? shows}) =>
      _panes.putIfAbsent(peerId, () => {})[isAway] = shows;

  /// Safe from `dispose`, where provider state may not change.
  void paneClosed(String peerId, bool Function() isAway) {
    final left = _panes[peerId]?..remove(isAway);
    if (left == null || left.isNotEmpty) return;
    _panes.remove(peerId);
    _paged.remove(peerId);
  }

  /// Whether a scroll-up of [peerId] has nothing older on this device to read,
  /// until rows land below (the next [loadHistory] clears it).
  bool olderDone(String peerId) => _olderDone.contains(peerId);

  /// Reads the page of this device's rows just older than the oldest one in
  /// memory and puts it on top; the number of rows added. At the oldest row it
  /// marks [olderDone]; refuses past [hardCap], and before [loadHistory] read the
  /// newest rows (a preview or an arrival alone is no place to read on from).
  Future<int> loadOlder(String peerId) async {
    final list = state[peerId];
    if (list == null ||
        list.isEmpty ||
        !_toOldest.containsKey(peerId) ||
        _olderDone.contains(peerId) ||
        _loadingOlder.containsKey(peerId) ||
        list.length >= hardCap) {
      return 0;
    }
    final read = _loadingOlder[peerId] = _Read();
    try {
      // Rows that moved under a read make it start again, a few times at most:
      // the next scroll tries again.
      for (var attempt = 0; attempt < 5; attempt++) {
        final held = state[peerId] ?? const <ChatMessage>[];
        if (held.isEmpty) return 0;
        final top = _topOf(held);
        read.stale = false;
        final stored = await ref.read(storageServiceProvider).loadMessagesBefore(
              peerId: peerId,
              beforeTs: top?.timestamp.millisecondsSinceEpoch ?? _afterAll,
              beforeMid: top?.messageId,
              limit: olderPage,
            );
        final page = await _toChatMessages(stored);
        final done = stored.length < olderPage;
        final now = state[peerId] ?? const <ChatMessage>[];
        if (read.stale || _topOf(now)?.messageId != top?.messageId) {
          continue;
        }
        return _putOnTop(peerId, now, page, top: top, done: done);
      }
      return 0;
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load older messages for $peerId: $e');
      return 0;
    } finally {
      _loadingOlder.remove(peerId);
    }
  }

  /// Puts [page], read from [top] up, above the rows [now]; how many it added. The
  /// cards that stood above [top] take their place among them.
  int _putOnTop(String peerId, List<ChatMessage> now, List<ChatMessage> page,
      {required ChatMessage? top, required bool done}) {
    final held = _postsInMemory(peerId);
    final fresh = [
      for (final m in page)
        if (!held.containsKey(m.messageId)) m,
    ];
    if (done) _olderDone.add(peerId);
    _toOldest[peerId] = done;
    final landed = {for (final m in fresh) ?m.messageId};
    final cards = [
      for (final m in now)
        if (_isCardOnly(m) &&
            (top == null || m.timestamp.isBefore(top.timestamp)))
          m,
    ];
    final rows = _joined(fresh, [
      for (final m in _unsentRows(peerId,
          from: done || page.isEmpty ? null : page.first.timestamp,
          before: top?.timestamp))
        if (!now.any((n) => n.messageId == m.messageId)) m,
    ]);
    if (rows.isEmpty) return 0;
    _paged.add(peerId);
    state = {
      ...state,
      peerId: _joined([
        ...rows,
        for (final m in now)
          if (!cards.contains(m) && !landed.contains(m.messageId)) m,
      ], cards),
    };
    return rows.length;
  }

  /// Lets the [start] oldest rows of [peerId] go (the reader is far below
  /// them); a later scroll-up reads them again.
  void trimOlder(String peerId, int start) {
    final list = state[peerId];
    if (list == null || start <= 0 || start >= list.length) return;
    final kept = _withoutOldest(list, start);
    _olderDone.remove(peerId);
    if (_toOldest.containsKey(peerId)) _toOldest[peerId] = false;
    if (kept.length <= _maxMessages) _paged.remove(peerId);
    state = {...state, peerId: kept};
  }

  /// Stored rows as the pane shows them: reactions, file cards, reply targets.
  Future<List<ChatMessage>> _toChatMessages(
      List<storage_api.StoredMessage> stored) async {
    final messageIds = stored
        .where((m) => m.messageId != null)
        .map((m) => m.messageId!)
        .toList();
    ref
        .read(deletedMessagesProvider.notifier)
        .resolveReplyTargets(stored.map((m) => m.replyToMid), messageIds)
        .catchError((_) {});

    Map<String, Map<String, List<String>>> reactionsMap = {};
    if (messageIds.isNotEmpty) {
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
    }

    final fileIds = stored
        .where((m) => m.fileId != null)
        .map((m) => m.fileId!)
        .toSet();
    Map<String, FileAttachment> fileMap = {};
    for (final fid in fileIds) {
      try {
        final file = await _fileOf(fid);
        if (file != null) fileMap[fid] = file;
      } catch (_) {}
    }

    return stored
        .map((m) => ChatMessage(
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
              reactions:
                  m.messageId != null ? reactionsMap[m.messageId] : null,
              fileAttachment: m.fileId != null ? fileMap[m.fileId] : null,
              linkPreview: m.linkPreview,
              albumId: m.albumId,
            ))
        .toList();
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

  /// Add a file message optimistically (sender side).
  void addFileMessage(
    String peerId,
    String messageId,
    String fileName,
    int sizeBytes,
    String ext,
    bool isImage,
    String localPath, {
    String text = '',
    String? albumId,
  }) {
    ref.read(fileTransferProvider.notifier).queueSend(messageId, fileName);
    _addMessage(
      peerId,
      ChatMessage(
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

  /// Failed sends that went out again: their rows end once the new send is
  /// Rust's, and no reload brings their cards back meanwhile.
  final _sentAgain = <String>{};

  /// Our large sends to [peerId] whose post does not exist, as Rust keeps them
  /// across restarts. Null when they cannot be read.
  Future<List<node_api.LargeSendFfi>?> _largeSends(String peerId) async {
    try {
      return [
        for (final row in await node_api.storageNodeLargeSends())
          if (row.peerId == peerId && !_sentAgain.contains(row.messageId)) row,
      ];
    } catch (_) {
      return null;
    }
  }

  static ChatMessage _largeCard(node_api.LargeSendFfi row) => ChatMessage(
        text: row.text,
        isMe: true,
        timestamp: DateTime.fromMillisecondsSinceEpoch(row.timestamp),
        messageId: row.messageId,
        albumId: row.album,
        fileAttachment: FileAttachment(
          fileId: row.messageId,
          fileName: row.fileName,
          fileExt: row.fileExt,
          mimeType: 'application/octet-stream',
          sizeBytes: row.sizeBytes.toInt(),
          isImage: row.isImage,
          totalChunks: 0,
          isComplete: true,
          diskPath: row.path ?? '',
        ),
      );

  /// Takes the card of a large send without a post off the chat.
  Future<void> dropUnsent(String peerId, String messageId) async {
    applyDelete(peerId, messageId, 0);
    ref.read(fileTransferProvider.notifier).forgetSend(messageId);
    await PickedCopies.largeSendOver(messageId);
  }

  /// Sends the large file whose send [messageId] failed again: the same file,
  /// caption and album under a fresh id, since the first one may already be
  /// bound to rows Rust still clears. Its card stands at the end of the chat,
  /// where the post will be, and the failed one goes; its row only once Rust
  /// has the new send, so a kill in between leaves one of the two.
  Future<void> resendFile(String messageId) async {
    final transfers = ref.read(fileTransferProvider.notifier);
    final peerId = transfers.sendPeerOf(messageId);
    if (peerId == null || !transfers.isNotSent(messageId)) return;
    final failed = state[peerId]
        ?.where((m) => m.messageId == messageId)
        .firstOrNull;
    final file = failed?.fileAttachment;
    final path = file?.diskPath;
    if (failed == null || file == null || path == null) return;
    final again = ref.read(networkServiceProvider).mintDmMessageId(peerId);
    _sentAgain.add(messageId);
    PickedCopies.largeSendAgain(messageId, again);
    addFileMessage(peerId, again, file.fileName, file.sizeBytes, file.fileExt,
        file.isImage, path,
        text: failed.text, albumId: failed.albumId);
    await dropUnsent(peerId, messageId);
    await transfers.sendFile(
      peerId: peerId,
      filePath: path,
      messageId: again,
      messageText: failed.text,
      album: failed.albumId,
      viaNode: true,
      name: file.fileName,
      isImage: file.isImage,
    );
    if (transfers.isNotSent(again)) return;
    await node_api.storageNodeEndLargeSend(messageId: messageId);
  }

  /// Update a message's file attachment (e.g., when file transfer completes).
  void updateFileAttachment(String peerId, String fileId, FileAttachment attachment) {
    final messages = state[peerId];
    if (messages == null) return;
    final updated = messages.map((m) {
      if (m.fileAttachment?.fileId == fileId) {
        return m.copyWith(fileAttachment: attachment);
      }
      return m;
    }).toList();
    final map = Map.of(state);
    map[peerId] = updated;
    state = map;
  }

  /// Load just the last message for each given peer ID (for home dashboard
  /// previews). Skips peers already in memory.
  Future<void> loadLastMessagePreviews(List<String> peerIds) async {
    final storageService = ref.read(storageServiceProvider);
    final read = <String, List<ChatMessage>>{};
    for (final peerId in peerIds) {
      if (state.containsKey(peerId)) continue;
      try {
        final stored = await storageService.loadMessages(
          peerId: peerId,
          limit: 1,
        );
        if (stored.isNotEmpty) {
          final m = stored.first;
          read[peerId] = [
            ChatMessage(
              text: m.text,
              isMe: m.isMine,
              timestamp: DateTime.fromMillisecondsSinceEpoch(m.timestamp),
              messageId: m.messageId,
            ),
          ];
        }
      } catch (_) {}
    }
    // What came into memory during the reads stays: a chat may have been opened.
    if (read.isNotEmpty) state = {...read, ...state};
  }

  /// Clear cached messages for a peer (forces reload from DB on next view).
  void clearPeerCache(String peerId) {
    _olderDone.remove(peerId);
    _toOldest.remove(peerId);
    _paged.remove(peerId);
    final updated = Map.of(state);
    updated.remove(peerId);
    state = updated;
  }

  /// Max messages kept in memory per conversation.
  static const _maxMessages = 200;

  /// [inPlace]: where its time puts it, for a late one whose place is not at the end.
  void _addMessage(String peerId, ChatMessage message,
      {bool inPlace = false}) {
    final current = state[peerId] ?? <ChatMessage>[];
    // Guard against duplicate inserts of the same identified message. Messages
    // without a messageId (system/failure notices) always append.
    if (message.messageId != null &&
        current.any((m) => m.messageId == message.messageId)) {
      return;
    }
    // Plain append in ARRIVAL order. Deliberately NOT sorted by timestamp here:
    // timestamps are the SENDER's wall clock, and across skewed machines a sort
    // reorders the live conversation. Out-of-order arrivals are fixed by the
    // `DmSyncCompleted` -> `loadHistory()` resort, which reads the DB in order.
    final past = current.length + 1 - _capOf(peerId);
    if (past > 0) {
      _olderDone.remove(peerId);
      if (_toOldest.containsKey(peerId)) _toOldest[peerId] = false;
    }
    final updated = Map.of(state);
    final rows = [...past > 0 ? _withoutOldest(current, past) : current];
    final below = inPlace
        ? rows.indexWhere((m) => m.timestamp.isAfter(message.timestamp))
        : -1;
    rows.insert(below < 0 ? rows.length : below, message);
    updated[peerId] = rows;
    state = updated;
  }

  /// Rows an arrival leaves in memory. The ones a scroll-up read stay while the
  /// reader may be among them; the pane lets them go once the reader is back down.
  int _capOf(String peerId) =>
      _paged.contains(peerId) ? hardCap : _maxMessages;

  List<ChatMessage> _withoutOldest(List<ChatMessage> rows, int n) =>
      withoutOldest(rows, n,
          atOf: (m) => m.timestamp, keeps: _isOnItsWay);
}

/// One read of a conversation's rows under way; [stale] once a row may have landed
/// after it began, so it reads again.
class _Read {
  bool stale = false;
}

class _Load extends _Read {
  /// The calls the next read answers.
  var asked = <Completer<bool>>[];
}

/// Sort by timestamp with the ORIGINAL index as tie-break — a stable sort.
/// `List.sort` is unstable: messages sharing a millisecond (fast spam) would
/// otherwise swap randomly on every loadHistory merge.
List<ChatMessage> _stableSortByTimestamp(List<ChatMessage> list) {
  final entries = list.asMap().entries.toList()
    ..sort((a, b) {
      final c = a.value.timestamp.compareTo(b.value.timestamp);
      return c != 0 ? c : a.key.compareTo(b.key);
    });
  return [for (final e in entries) e.value];
}

final chatProvider =
    NotifierProvider<ChatNotifier, Map<String, List<ChatMessage>>>(
        ChatNotifier.new);

/// Lightweight derived provider: only the last message per peer, so the shell
/// and sidebar don't rebuild on every message in any conversation.
///
/// A Notifier purely for [updateShouldNotify]: the recompute mints a fresh Map
/// on EVERY chatProvider mutation, so identity `==` notified the root anyway.
final lastDmMessageProvider =
    NotifierProvider<LastDmMessageNotifier, Map<String, ChatMessage>>(
        LastDmMessageNotifier.new);

class LastDmMessageNotifier extends Notifier<Map<String, ChatMessage>> {
  @override
  Map<String, ChatMessage> build() {
    final history = ref.watch(chatProvider);
    // A file that was not sent is not the conversation's last word.
    final unsent = ref.watch(notSentIdsProvider);
    return {
      for (final entry in history.entries)
        entry.key: ?entry.value.reversed
            .where((m) => !unsent.contains(m.messageId))
            .firstOrNull,
    };
  }

  @override
  bool updateShouldNotify(
          Map<String, ChatMessage> previous, Map<String, ChatMessage> next) =>
      !mapEquals(previous, next);
}
