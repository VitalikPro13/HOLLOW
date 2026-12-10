import 'package:hollow/src/rust/api/network.dart' as ffi;

/// Thin wrapper around the FFI network layer for testability.
class NetworkService {
  Future<String> startNode() => ffi.startNode();

  Future<ffi.NetworkEvent?> pollNetworkEvent() => ffi.pollNetworkEvent();

  Stream<ffi.NetworkEvent> watchNetworkEvents() => ffi.watchNetworkEvents();

  Future<String?> getLocalPeerId() => ffi.getLocalPeerId();

  Future<String?> getOlmFingerprint() => ffi.getOlmFingerprint();

  Future<void> sendMessage({
    required String peerId,
    required String text,
    required String messageId,
    String? replyToMid,
    ffi.LinkPreviewRef? linkPreview,
  }) => ffi.sendMessage(
    peerId: peerId,
    text: text,
    messageId: messageId,
    replyToMid: replyToMid,
    linkPreview: linkPreview,
  );

  Future<void> sendChannelMessage({
    required String serverId,
    required String channelId,
    required String text,
    required String messageId,
    String? replyToMid,
    ffi.LinkPreviewRef? linkPreview,
  }) => ffi.sendChannelMessage(
    serverId: serverId,
    channelId: channelId,
    text: text,
    messageId: messageId,
    replyToMid: replyToMid,
    linkPreview: linkPreview,
  );

  /// A new message id for a DM to [peerId] (the friend's master id): only our
  /// identity can carry it there. Throws while the node is not running.
  String mintDmMessageId(String peerId) => ffi.mintDmMessageId(peerId: peerId);

  /// A new message id for a post in this channel; only our identity can carry it.
  String mintChannelMessageId(String serverId, String channelId) =>
      ffi.mintChannelMessageId(serverId: serverId, channelId: channelId);

  Future<void> joinRoom({required String roomCode}) =>
      ffi.joinRoom(roomCode: roomCode);

  Future<void> stopNode() => ffi.stopNode();
}
