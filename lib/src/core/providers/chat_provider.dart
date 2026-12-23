import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/deleted_messages_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/service_providers.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;

class ChatNotifier extends Notifier<Map<String, List<ChatMessage>>> {
  @override
  Map<String, List<ChatMessage>> build() => {};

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
    ref.read(unreadProvider.notifier).markDmSeen(peerId, messageId);
    return messageId;
  }

  /// Receive a message from a peer; Rust persists it with the sender's timestamp.
  void receiveMessage(String fromPeer, String text, int timestamp,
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
      if (current != null &&
          current.any((m) => m.messageId == msg.messageId)) {
        return;
      }
    }
    _addMessage(fromPeer, msg);
  }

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
    final updatedList = List<ChatMessage>.from(current);
    updatedList[idx] = updatedList[idx].copyWith(
      timestamp: DateTime.fromMillisecondsSinceEpoch(timestampMs),
      signature: signature,
      publicKey: publicKey,
    );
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
    final transfers = ref.read(fileTransferProvider.notifier);
    final notSent = transfers.isNotSent(messageId);
    if (notSent || transfers.isPreparing(messageId)) {
      // There is no post to delete anywhere, only this card and what would
      // send it. One whose post was stored a moment ago is deleted as any is.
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

  /// Load chat history from SQLCipher for a peer.
  /// False when the local read failed, so the pane can offer a retry.
  Future<bool> loadHistory(String peerId) async {
    try {
      final storageService = ref.read(storageServiceProvider);
      final transfers = ref.read(fileTransferProvider.notifier);
      // Before the rows: a send whose row came after they were read is not over.
      final kept = transfers.keptSends;
      // Before the posts: a send that becomes one in between is then in both,
      // never in neither.
      final unsent = await _unsentSends(peerId);
      final stored = await storageService.loadMessages(
        peerId: peerId,
        limit: 200,
      );
      final messages = await _toChatMessages(stored);
      final loadedIds = messages
          .where((m) => m.messageId != null)
          .map((m) => m.messageId!)
          .toSet();
      final over = unsent == null
          ? const <String, ChatMessage?>{}
          : await _endedSends(peerId, kept,
              held: {for (final row in unsent) row.messageId},
              loaded: loadedIds);

      // DB is the source of truth, but preserve in-memory messages not yet in the
      // snapshot: a message arriving mid-load, optimistic in-flight sends, and the
      // older rows a scroll-up read.
      final existing = state[peerId] ?? const <ChatMessage>[];
      final carryOver = [
        for (final m in existing)
          if (m.messageId != null && !loadedIds.contains(m.messageId))
            if (!over.containsKey(m.messageId)) m else ?over[m.messageId],
      ];
      final held = {...loadedIds, for (final m in carryOver) m.messageId!};
      final cards = <ChatMessage>[];
      for (final row in unsent ?? const <node_api.LargeSendFfi>[]) {
        if (loadedIds.contains(row.messageId)) continue;
        transfers.restoreSend(row);
        if (!held.contains(row.messageId)) cards.add(_unsentCard(row));
      }
      // STABLE sort: List.sort is unstable and timestamps are millisecond
      // wall-clock, so rapid messages share a millisecond and an unstable resort
      // shuffles them. Tie-break by pre-sort index instead.
      final merged =
          _stableSortByTimestamp([...messages, ...cards, ...carryOver]);
      // Rows may have landed below the oldest one read (the history fill), so a
      // pane at its top may read again.
      _olderDone.remove(peerId);
      final updated = Map.of(state);
      updated[peerId] = merged;
      state = updated;
      for (final mid in over.keys) {
        transfers.forgetSend(mid);
        unawaited(PickedCopies.largeSendOver(mid));
      }

      // Self-heal the unread pill: if the newest message here is our own there is
      // nothing for US to read, so advance the seen-pointer to it.
      final newest = merged.where(_isPost).lastOrNull;
      if (newest != null && newest.isMe) {
        ref.read(unreadProvider.notifier).markDmSeen(peerId, newest.messageId);
      }
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load history for $peerId: $e');
      return false;
    }
    return true;
  }

  /// Whether [m] is a stored message, not a card whose file has no post.
  bool _isPost(ChatMessage m) =>
      m.messageId != null &&
      !ref.read(fileTransferProvider.notifier).hasNoPost(m.messageId!);

  /// The newest message of [peerId] in memory that is a post.
  String? newestPostOf(String peerId) =>
      (state[peerId] ?? const []).where(_isPost).lastOrNull?.messageId;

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

  /// Rows a conversation keeps in memory once scrolled up: older pages stop here.
  static const hardCap = 2000;

  /// Rows kept once the reader is back within this many of the newest.
  static const softCap = 1000;

  /// Conversations whose oldest row on this device is in memory.
  final _olderDone = <String>{};
  final _loadingOlder = <String>{};

  /// Conversations holding rows a scroll-up read: arrivals keep them.
  final _paged = <String>{};

  /// Whether a scroll-up of [peerId] has nothing older on this device to read,
  /// until rows land below (the next [loadHistory] clears it).
  bool olderDone(String peerId) => _olderDone.contains(peerId);

  /// Reads the page of this device's rows just older than the oldest one in
  /// memory and puts it on top; the number of rows added. At the oldest row it
  /// marks [olderDone]; refuses past [hardCap].
  Future<int> loadOlder(String peerId) async {
    final list = state[peerId];
    if (list == null ||
        list.isEmpty ||
        _olderDone.contains(peerId) ||
        _loadingOlder.contains(peerId) ||
        list.length >= hardCap) {
      return 0;
    }
    // A send without a post is no row to read older ones from: it may stand
    // far above the oldest one read.
    final top = list.firstWhere(_isPost, orElse: () => list.first);
    _loadingOlder.add(peerId);
    try {
      final stored = await ref.read(storageServiceProvider).loadMessagesBefore(
            peerId: peerId,
            beforeTs: top.timestamp.millisecondsSinceEpoch,
            beforeMid: top.messageId,
            limit: olderPage,
          );
      final page = await _toChatMessages(stored);
      final now = state[peerId] ?? const <ChatMessage>[];
      final held = {
        for (final m in now)
          if (m.messageId != null) m.messageId!
      };
      final fresh = [
        for (final m in page)
          if (m.messageId == null || !held.contains(m.messageId)) m
      ];
      if (stored.length < olderPage) _olderDone.add(peerId);
      if (fresh.isEmpty) return 0;
      _paged.add(peerId);
      final all = [...fresh, ...now];
      state = {
        ...state,
        peerId: now.any((m) => m.messageId != null && !_isPost(m))
            ? _stableSortByTimestamp(all)
            : all,
      };
      return fresh.length;
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load older messages for $peerId: $e');
      return 0;
    } finally {
      _loadingOlder.remove(peerId);
    }
  }

  /// Lets the [start] oldest rows of [peerId] go (the reader is far below
  /// them); a later scroll-up reads them again.
  void trimOlder(String peerId, int start) {
    final list = state[peerId];
    if (list == null || start <= 0 || start >= list.length) return;
    final kept = list.sublist(start);
    _olderDone.remove(peerId);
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
        final info = await storage_api.getFileMetadata(fileId: fid);
        if (info != null) {
          fileMap[fid] = FileAttachment(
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
    ref.read(fileTransferProvider.notifier).queueSend(messageId);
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
  Future<List<node_api.LargeSendFfi>?> _unsentSends(String peerId) async {
    try {
      return [
        for (final row in await node_api.storageNodeLargeSends())
          if (row.peerId == peerId && !_sentAgain.contains(row.messageId)) row,
      ];
    } catch (_) {
      return null;
    }
  }

  static ChatMessage _unsentCard(node_api.LargeSendFfi row) => ChatMessage(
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
    final updated = Map.of(state);
    var changed = false;
    for (final peerId in peerIds) {
      if (state.containsKey(peerId)) continue;
      try {
        final stored = await storageService.loadMessages(
          peerId: peerId,
          limit: 1,
        );
        if (stored.isNotEmpty) {
          final m = stored.first;
          updated[peerId] = [
            ChatMessage(
              text: m.text,
              isMe: m.isMine,
              timestamp: DateTime.fromMillisecondsSinceEpoch(m.timestamp),
              messageId: m.messageId,
            ),
          ];
          changed = true;
        }
      } catch (_) {}
    }
    if (changed) state = updated;
  }

  /// Clear cached messages for a peer (forces reload from DB on next view).
  void clearPeerCache(String peerId) {
    _olderDone.remove(peerId);
    _paged.remove(peerId);
    final updated = Map.of(state);
    updated.remove(peerId);
    state = updated;
  }

  /// Max messages kept in memory per conversation.
  static const _maxMessages = 200;

  void _addMessage(String peerId, ChatMessage message) {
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
    var list = <ChatMessage>[...current, message];
    // Rows a scroll-up read stay while the reader may be among them; the pane
    // lets them go once the reader is back down.
    final cap = _paged.contains(peerId) ? hardCap : _maxMessages;
    if (list.length > cap) {
      list = list.sublist(list.length - cap);
      _olderDone.remove(peerId);
    }
    final updated = Map.of(state);
    updated[peerId] = list;
    state = updated;
  }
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
    return {
      for (final entry in history.entries)
        if (entry.value.isNotEmpty) entry.key: entry.value.last,
    };
  }

  @override
  bool updateShouldNotify(
          Map<String, ChatMessage> previous, Map<String, ChatMessage> next) =>
      !mapEquals(previous, next);
}
