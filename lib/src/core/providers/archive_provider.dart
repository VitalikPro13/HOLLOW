import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/archive_conversation.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart' show ProviderRead;
import 'package:hollow/src/rust/api/archive.dart' as archive_api;
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/core/services/setting_edits.dart';

/// Controls whether the Archive tab is open (replaces main content area).
final archiveTabOpenProvider = StateProvider<bool>((ref) => false);

/// The Archive's three views: this device's conversations, the servers' vault
/// files, and archives someone exported.
enum ArchiveSection { messages, vault, imported }

final archiveSectionProvider =
    StateProvider<ArchiveSection>((ref) => ArchiveSection.messages);

/// Currently selected DM peer in the archive viewer.
final archiveSelectedDmProvider = StateProvider<String?>((ref) => null);

/// Currently selected channel ("serverId:channelId" composite key).
final archiveSelectedChannelProvider = StateProvider<String?>((ref) => null);

/// Opens one conversation in the archive viewer and resets what belonged to the
/// last one (sender filter, search, a pending date jump). Called from the tap,
/// never from a build: a provider written during build asserts.
void selectArchiveConversation(ProviderRead read,
    {String? dm, String? channel}) {
  read(archiveSelectedDmProvider.notifier).state = dm;
  read(archiveSelectedChannelProvider.notifier).state = channel;
  resetArchiveViewerState(read);
}

/// Clears the viewer's per-conversation state.
void resetArchiveViewerState(ProviderRead read) {
  read(archiveFilterSenderProvider.notifier).state = null;
  read(archiveMessageSearchOpenProvider.notifier).state = false;
  read(archiveMessageSearchQueryProvider.notifier).state = '';
  read(archiveSearchMatchIndexProvider.notifier).state = 0;
  read(archiveJumpToDateProvider.notifier).state = null;
}

/// Search query for filtering the conversation list.
final archiveSearchProvider = StateProvider<String>((ref) => '');

/// Selected sender ID for filtering channel messages in archive (null = show all).
final archiveFilterSenderProvider = StateProvider<String?>((ref) => null);

/// Whether the in-message search bar is open in the archive viewer.
final archiveMessageSearchOpenProvider = StateProvider<bool>((ref) => false);

/// The current in-message search query text.
final archiveMessageSearchQueryProvider = StateProvider<String>((ref) => '');

/// Current match index (0-based) for navigating between search results.
final archiveSearchMatchIndexProvider = StateProvider<int>((ref) => 0);

/// Target date for jump-to-date in archive viewers (null = no jump pending).
final archiveJumpToDateProvider = StateProvider<DateTime?>((ref) => null);

/// Selected channel within an imported server archive (null = first channel).
final importedArchiveSelectedChannelProvider = StateProvider<String?>((ref) => null);

/// A single edit history entry.
class ArchiveEditEntry {
  final String messageId;
  final String oldText;
  final String newText;
  final DateTime editedAt;
  final String? signature;
  final String? publicKey;
  final String? prevSignature;
  final String? prevPublicKey;
  final int? prevTimestampMs;

  const ArchiveEditEntry({
    required this.messageId,
    required this.oldText,
    required this.newText,
    required this.editedAt,
    this.signature,
    this.publicKey,
    this.prevSignature,
    this.prevPublicKey,
    this.prevTimestampMs,
  });
}

/// Loads edit history for a DM conversation (keyed by peerId).
/// Returns a map of messageId -> list of edits.
final archiveDmEditsProvider = FutureProvider.autoDispose
    .family<Map<String, List<ArchiveEditEntry>>, String>((ref, peerId) async {
  final messages = await storage_api.loadAllDmMessages(peerId: peerId);
  final editedIds = messages
      .where((m) => m.messageId != null && m.editedAt != null)
      .map((m) => m.messageId!)
      .toList();
  if (editedIds.isEmpty) return {};
  final edits = await storage_api.loadMessageEdits(messageIds: editedIds);
  final map = <String, List<ArchiveEditEntry>>{};
  for (final e in edits) {
    map.putIfAbsent(e.messageId, () => []).add(ArchiveEditEntry(
      messageId: e.messageId,
      oldText: e.oldText,
      newText: e.newText,
      editedAt: DateTime.fromMillisecondsSinceEpoch(e.editedAt),
      signature: e.signature,
      publicKey: e.publicKey,
      prevSignature: e.prevSignature,
      prevPublicKey: e.prevPublicKey,
      prevTimestampMs: e.prevTimestamp,
    ));
  }
  return map;
});

/// Loads edit history for a channel conversation (keyed by "serverId:channelId").
final archiveChannelEditsProvider = FutureProvider.autoDispose
    .family<Map<String, List<ArchiveEditEntry>>, String>((ref, key) async {
  final parts = key.split(':');
  if (parts.length < 2) return {};
  final serverId = parts[0];
  final channelId = parts.sublist(1).join(':');
  final messages = await storage_api.loadAllChannelMessages(
    serverId: serverId, channelId: channelId);
  final editedIds = messages
      .where((m) => m.messageId != null && m.editedAt != null)
      .map((m) => m.messageId!)
      .toList();
  if (editedIds.isEmpty) return {};
  final edits = await storage_api.loadMessageEdits(messageIds: editedIds);
  final map = <String, List<ArchiveEditEntry>>{};
  for (final e in edits) {
    map.putIfAbsent(e.messageId, () => []).add(ArchiveEditEntry(
      messageId: e.messageId,
      oldText: e.oldText,
      newText: e.newText,
      editedAt: DateTime.fromMillisecondsSinceEpoch(e.editedAt),
      signature: e.signature,
      publicKey: e.publicKey,
      prevSignature: e.prevSignature,
      prevPublicKey: e.prevPublicKey,
      prevTimestampMs: e.prevTimestamp,
    ));
  }
  return map;
});

/// All DM peers with message counts.
final archiveDmListProvider =
    FutureProvider<List<ArchiveDmEntry>>((ref) async {
  final peerIds = await storage_api.getDmPeerIds();
  final entries = <ArchiveDmEntry>[];
  for (final pid in peerIds) {
    final count = await storage_api.countDmMessages(peerId: pid);
    if (count > 0) {
      entries.add(ArchiveDmEntry(peerId: pid, messageCount: count));
    }
  }
  entries.sort((a, b) => b.messageCount.compareTo(a.messageCount));
  return entries;
});

/// All servers with their channels that have message history.
final archiveChannelListProvider =
    FutureProvider<List<ArchiveChannelGroup>>((ref) async {
  final gate = ref.watch(ageGateProvider);
  final servers = await crdt_api.getJoinedServers();
  final groups = <ArchiveChannelGroup>[];
  for (final server in servers) {
    final channels = shownChannels(
        gate, await ChannelListNotifier.fetchChannels(server.serverId));
    final entries = <ArchiveChannelEntry>[];
    for (final ch in channels.values) {
      if (ch.channelType == ChannelType.voice) continue;
      final count = await storage_api.countChannelMessagesFfi(
        serverId: server.serverId,
        channelId: ch.channelId,
      );
      if (count == 0) continue;
      entries.add(ArchiveChannelEntry(
        serverId: server.serverId,
        serverName: server.name,
        channelId: ch.channelId,
        channelName: ch.name,
        messageCount: count,
      ));
    }
    if (entries.isNotEmpty) {
      groups.add(ArchiveChannelGroup(
        serverId: server.serverId,
        serverName: server.name,
        channels: entries,
      ));
    }
  }
  return groups;
});

/// Load all DM messages for a peer (including deleted). Auto-disposes on key change.
final archiveDmMessagesProvider = FutureProvider.autoDispose
    .family<List<ChatMessage>, String>((ref, peerId) async {
  final stored = await storage_api.loadAllDmMessages(peerId: peerId);

  final messageIds = stored
      .where((m) => m.messageId != null)
      .map((m) => m.messageId!)
      .toList();
  final reactionsMap = <String, Map<String, List<String>>>{};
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

  final fileIds =
      stored.where((m) => m.fileId != null).map((m) => m.fileId!).toSet();
  final fileMap = <String, FileAttachment>{};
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
            hiddenAt: m.hiddenAt != null
                ? DateTime.fromMillisecondsSinceEpoch(m.hiddenAt!)
                : null,
            replyToMid: m.replyToMid,
            reactions:
                m.messageId != null ? reactionsMap[m.messageId] : null,
            fileAttachment: m.fileId != null ? fileMap[m.fileId] : null,
            albumId: m.albumId,
            linkPreview: m.linkPreview,
          ))
      .toList();
});

/// Load all channel messages (including deleted). Auto-disposes on key change.
/// Key format: "serverId:channelId".
final archiveChannelMessagesProvider = FutureProvider.autoDispose
    .family<List<ChannelChatMessage>, String>((ref, key) async {
  final parts = key.split(':');
  if (parts.length < 2) return [];
  final serverId = parts[0];
  final channelId = parts.sublist(1).join(':');

  final stored = await storage_api.loadAllChannelMessages(
    serverId: serverId,
    channelId: channelId,
  );

  final messageIds = stored
      .where((m) => m.messageId != null)
      .map((m) => m.messageId!)
      .toList();
  final reactionsMap = <String, Map<String, List<String>>>{};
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

  final fileIds =
      stored.where((m) => m.fileId != null).map((m) => m.fileId!).toSet();
  final fileMap = <String, FileAttachment>{};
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
        );
      }
    } catch (_) {}
  }

  return stored
      .map((m) => ChannelChatMessage(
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
            hiddenAt: m.hiddenAt != null
                ? DateTime.fromMillisecondsSinceEpoch(m.hiddenAt!)
                : null,
            replyToMid: m.replyToMid,
            reactions:
                m.messageId != null ? reactionsMap[m.messageId] : null,
            fileAttachment: m.fileId != null ? fileMap[m.fileId] : null,
            albumId: m.albumId,
            linkPreview: m.linkPreview,
          ))
      .toList();
});

/// Selected imported archive file path.
final selectedImportedArchiveProvider = StateProvider<String?>((ref) => null);

/// Persisted list of imported .hollow-archive file paths.
final importedArchivePathsProvider =
    AsyncNotifierProvider<ImportedArchivePathsNotifier, List<String>>(
        ImportedArchivePathsNotifier.new);

/// The setting that lists the imported archives by path.
const kImportedArchivePathsSetting = 'imported_archive_paths';

class ImportedArchivePathsNotifier extends AsyncNotifier<List<String>> {
  static const _settingsKey = kImportedArchivePathsSetting;

  @override
  Future<List<String>> build() async =>
      _shown(await storage_api.loadSetting(key: _settingsKey));

  /// The stored list as this run finds it, gone files left out. Filtered
  /// here, never saved: a list read while the launch keeps the picks an
  /// earlier version stored would overwrite what that wrote.
  static List<String> _shown(String? raw) => [
        for (final path in _stored(raw))
          if (File(PickedCopies.resolveStored(path)).existsSync())
            PickedCopies.resolveStored(path),
      ];

  static List<String> _stored(String? raw) {
    if (raw == null || raw.isEmpty) return [];
    try {
      return (jsonDecode(raw) as List).cast<String>().toList();
    } catch (_) {
      return [];
    }
  }

  /// Edits the STORED list, never the one this notifier holds: that one can
  /// predate the launch's rewrite of the list (`stored_picks.dart`).
  Future<void> _edit(List<String>? Function(List<String> stored) edit) async {
    final raw = await editSetting(_settingsKey, (raw) {
      final next = edit(_stored(raw));
      return next == null ? null : jsonEncode(next);
    });
    state = AsyncData(_shown(raw));
  }

  Future<void> addPath(String path) => _edit(
      (stored) => stored.contains(path) ? null : [...stored, path]);

  Future<void> removePath(String path) async {
    await _edit((stored) => [
          for (final s in stored)
            if (s != path && PickedCopies.resolveStored(s) != path) s,
        ]);
    unawaited(PickedCopies.forget([path]));
    if (ref.read(selectedImportedArchiveProvider) == path) {
      ref.read(selectedImportedArchiveProvider.notifier).state = null;
    }
  }
}

/// Quick-verify an imported archive (manifest + signatures only).
final importedArchiveVerifyProvider =
    FutureProvider.family<archive_api.ArchiveVerifyResult, String>(
        (ref, path) async {
  return await archive_api.verifyArchive(archivePath: path);
});

/// Full-load an imported archive. Auto-disposes when user navigates away, and
/// takes the attachment copies this load sealed for the viewer with it.
final importedArchiveDataProvider =
    FutureProvider.autoDispose.family<archive_api.ArchiveData, String>(
        (ref, path) async {
  var closed = false;
  ref.onDispose(() => closed = true);
  final data = await archive_api.loadArchive(archivePath: path);
  final dir = data.filesDir;
  if (dir != null) {
    void close() => unawaited(
        archive_api.closeArchiveView(filesDir: dir).catchError((_) {}));
    // Closed while it loaded: nothing will show these copies.
    closed ? close() : ref.onDispose(close);
  }
  return data;
});

List<ChatMessage> convertArchiveDmMessages(
    archive_api.ArchiveData data, String localPeerId) {
  final fileMap = {for (final f in data.files) f.fileId: f};
  return data.messages.map((m) {
    final reactions = <String, List<String>>{};
    for (final r in m.reactions) {
      reactions.putIfAbsent(r.emoji, () => []).add(r.peerId);
    }
    FileAttachment? fileAttachment;
    if (m.fileId != null && fileMap.containsKey(m.fileId)) {
      final f = fileMap[m.fileId]!;
      String? diskPath;
      if (f.included && data.filesDir != null) {
        diskPath = '${data.filesDir}/${f.fileId}.${f.fileExt}';
      }
      fileAttachment = FileAttachment(
        fileId: f.fileId, fileName: f.fileName, fileExt: f.fileExt,
        mimeType: f.mimeType, sizeBytes: f.sizeBytes.toInt(),
        isImage: f.isImage, width: f.width, height: f.height,
        totalChunks: 1, chunksReceived: f.included ? 1 : 0,
        isComplete: f.included, diskPath: diskPath,
      );
    }
    return ChatMessage(
      text: m.text, isMe: m.senderId == localPeerId,
      timestamp: DateTime.fromMillisecondsSinceEpoch(m.timestamp),
      signature: m.signature, publicKey: m.publicKey, messageId: m.messageId,
      editedAt: m.editedAt != null ? DateTime.fromMillisecondsSinceEpoch(m.editedAt!) : null,
      hiddenAt: m.hiddenAt != null ? DateTime.fromMillisecondsSinceEpoch(m.hiddenAt!) : null,
      replyToMid: m.replyToMid,
      reactions: reactions.isNotEmpty ? reactions : null,
      fileAttachment: fileAttachment,
      // The Rust loader already verified this row against the v2 payload with every
      // signed field in hand; carry its verdict rather than re-deriving one.
      archiveSignatureValid: m.signatureValid,
      albumId: m.albumId,
    );
  }).toList();
}

List<ChannelChatMessage> convertArchiveChannelMessages(
    archive_api.ArchiveData data, String localPeerId) {
  final fileMap = {for (final f in data.files) f.fileId: f};
  return data.messages.map((m) {
    final reactions = <String, List<String>>{};
    for (final r in m.reactions) {
      reactions.putIfAbsent(r.emoji, () => []).add(r.peerId);
    }
    FileAttachment? fileAttachment;
    if (m.fileId != null && fileMap.containsKey(m.fileId)) {
      final f = fileMap[m.fileId]!;
      String? diskPath;
      if (f.included && data.filesDir != null) {
        diskPath = '${data.filesDir}/${f.fileId}.${f.fileExt}';
      }
      fileAttachment = FileAttachment(
        fileId: f.fileId, fileName: f.fileName, fileExt: f.fileExt,
        mimeType: f.mimeType, sizeBytes: f.sizeBytes.toInt(),
        isImage: f.isImage, width: f.width, height: f.height,
        totalChunks: 1, chunksReceived: f.included ? 1 : 0,
        isComplete: f.included, diskPath: diskPath,
      );
    }
    return ChannelChatMessage(
      senderId: m.senderId, text: m.text, isMe: m.senderId == localPeerId,
      timestamp: DateTime.fromMillisecondsSinceEpoch(m.timestamp),
      signature: m.signature, publicKey: m.publicKey, messageId: m.messageId,
      editedAt: m.editedAt != null ? DateTime.fromMillisecondsSinceEpoch(m.editedAt!) : null,
      hiddenAt: m.hiddenAt != null ? DateTime.fromMillisecondsSinceEpoch(m.hiddenAt!) : null,
      replyToMid: m.replyToMid,
      reactions: reactions.isNotEmpty ? reactions : null,
      fileAttachment: fileAttachment,
      // See the DM converter above — the loader's v2 verdict is authoritative.
      archiveSignatureValid: m.signatureValid,
      albumId: m.albumId,
    );
  }).toList();
}
