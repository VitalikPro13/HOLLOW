import 'dart:io';

import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:path/path.dart' as p;

/// Rust's side of a large send, as far as Dart sees it: the row it keeps until
/// the post is stored (`storage/messages/large_sends.rs`). A mock that answers
/// unknown calls with a future that never completes needs it wherever a DM is
/// loaded, or the load hangs.
mixin LargeSendRows implements RustLibApi {
  final large = <String, node_api.LargeSendFfi>{};
  final largeEnded = <String>[];

  /// Whether the post [messageId] is stored, on a page the chat shows or not.
  bool postStored(String messageId) => false;

  void forgetLarge() {
    large.clear();
    largeEnded.clear();
  }

  /// Keeps a row for the send Dart asks for; false when Rust sends the file the
  /// ordinary way.
  bool takeLarge(
      {required String? peer,
      required String mid,
      required String path,
      required String text,
      required String? album}) {
    if (peer == null || File(path).lengthSync() <= kMaxFileSendBytes) {
      return false;
    }
    final name = p.basename(path);
    large[mid] = node_api.LargeSendFfi(
      messageId: mid,
      peerId: peer,
      text: text,
      fileName: name,
      fileExt: name.split('.').last,
      isImage: false,
      sizeBytes: BigInt.from(File(path).lengthSync()),
      album: album,
      timestamp: DateTime.now().millisecondsSinceEpoch,
      path: path,
      running: true,
      previewDue: false,
    );
    return true;
  }

  /// The row [mid] once no pass runs for it: given up for [failed], waiting else.
  /// An album's file keeps its time, any other stands where it failed.
  void settleLarge(String mid, {String? failed}) {
    final row = large[mid];
    if (row == null) return;
    large[mid] = node_api.LargeSendFfi(
      messageId: row.messageId,
      peerId: row.peerId,
      text: row.text,
      fileName: row.fileName,
      fileExt: row.fileExt,
      isImage: row.isImage,
      sizeBytes: row.sizeBytes,
      album: row.album,
      timestamp: failed == null || row.album != null
          ? row.timestamp
          : DateTime.now().millisecondsSinceEpoch,
      path: row.path,
      failed: failed ?? row.failed,
      running: false,
      previewDue: row.previewDue,
    );
  }

  @override
  Future<List<node_api.LargeSendFfi>>
      crateApiStorageNodeStorageNodeLargeSends() async =>
          large.values.toList();

  @override
  Future<bool> crateApiStorageNodeStorageNodeEndLargeSend(
      {required String messageId}) async {
    largeEnded.add(messageId);
    return large.remove(messageId) != null;
  }

  @override
  Future<bool> crateApiStorageNodeStorageNodeLargeSendStored(
          {required String messageId}) async =>
      postStored(messageId);
}
