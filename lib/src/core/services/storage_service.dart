import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart';
import 'package:hollow/src/rust/api/storage.dart' as ffi;

/// Thin wrapper around the FFI storage layer for testability.
class StorageService {
  Future<void> openMessageStore() => ffi.openMessageStore();

  // `saveMessage` / `saveChannelMessage` are deliberately absent: they wrote
  // unsigned, message_id-less rows no peer would accept through sync. Message
  // rows come from the node's own signing send/receive paths.

  Future<List<ffi.StoredMessage>> loadMessages({
    required String peerId,
    required int limit,
  }) => ffi.loadMessages(peerId: peerId, limit: limit);

  /// The page of this device's DM rows just older than the cursor row, oldest-first.
  Future<List<ffi.StoredMessage>> loadMessagesBefore({
    required String peerId,
    required int beforeTs,
    String? beforeMid,
    required int limit,
  }) => ffi.loadMessagesBefore(
    peerId: peerId,
    beforeTs: beforeTs,
    beforeMid: beforeMid,
    limit: limit,
  );

  Future<List<ffi.StoredChannelMessage>> loadChannelMessages({
    required String serverId,
    required String channelId,
    required int limit,
  }) => ffi.loadChannelMessages(
    serverId: serverId,
    channelId: channelId,
    limit: limit,
  );

  /// The page of this device's rows just older than the cursor row, oldest-first.
  Future<List<ffi.StoredChannelMessage>> loadChannelMessagesBefore({
    required String serverId,
    required String channelId,
    required int beforeTs,
    String? beforeMid,
    required int limit,
  }) => ffi.loadChannelMessagesBefore(
    serverId: serverId,
    channelId: channelId,
    beforeTs: beforeTs,
    beforeMid: beforeMid,
    limit: limit,
  );

  /// The page of this device's rows just newer than the cursor row, oldest-first.
  Future<List<ffi.StoredChannelMessage>> loadChannelMessagesAfter({
    required String serverId,
    required String channelId,
    required int afterTs,
    String? afterMid,
    required int limit,
  }) => ffi.loadChannelMessagesAfter(
    serverId: serverId,
    channelId: channelId,
    afterTs: afterTs,
    afterMid: afterMid,
    limit: limit,
  );

  /// This device's visible rows of a channel among [messageIds], oldest-first.
  Future<List<ffi.StoredChannelMessage>> loadChannelMessagesByIds({
    required String serverId,
    required String channelId,
    required List<String> messageIds,
  }) => ffi.loadChannelMessagesByIds(
    serverId: serverId,
    channelId: channelId,
    messageIds: messageIds,
  );

  /// The pinned posts of a channel this device keeps, each as its pinner vouches.
  Future<ffi.PinnedHeld> loadPinnedMessages({
    required String serverId,
    required String channelId,
  }) => ffi.loadPinnedMessages(serverId: serverId, channelId: channelId);
}
