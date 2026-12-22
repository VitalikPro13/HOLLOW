// A DM's rows say the media budget took their bytes, on the first read and on a
// scroll-up page alike, so each card reads "Removed from this device to save
// space" and waits for a tap.
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'helpers/test_app.dart';
import 'helpers/test_data.dart';

const _evictedAt = 1764000000000;

storage_api.StoredMessage _row(int i) => storage_api.StoredMessage(
      id: i,
      peerId: kFriendPeerId1,
      text: '',
      isMine: false,
      timestamp: 1700000000000 + i * 1000,
      messageId: 'mid$i',
      fileId: 'f$i',
    );

class _Db implements RustLibApi {
  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessages(
          {required String peerId, required int limit}) async =>
      [_row(2)];

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessagesBefore(
          {required String peerId,
          required int beforeTs,
          String? beforeMid,
          required int limit}) async =>
      [_row(1)];

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
          {required String fileId}) async =>
      storage_api.StoredFileInfo(
        fileId: fileId,
        fileName: 'a.jpg',
        fileExt: 'jpg',
        mimeType: 'image/jpeg',
        sizeBytes: BigInt.one,
        chunkCount: 0,
        chunksReceived: 0,
        isImage: true,
        contextType: 'dm',
        contextId: kFriendPeerId1,
        senderId: kFriendPeerId1,
        isMine: false,
        createdAt: 0,
        evictedAt: _evictedAt,
      );

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: _Db()));

  test('an evicted file is evicted on the first read and on an older page',
      () async {
    final c = ProviderContainer(
        overrides: hollowTestOverrides(
            extra: [chatProvider.overrideWith(ChatNotifier.new)]));
    addTearDown(c.dispose);
    final chat = c.read(chatProvider.notifier);
    expect(await chat.loadHistory(kFriendPeerId1), isTrue);
    expect(await chat.loadOlder(kFriendPeerId1), 1);
    final files = [
      for (final m in c.read(chatProvider)[kFriendPeerId1]!) m.fileAttachment!
    ];
    expect([for (final f in files) f.fileId], ['f1', 'f2']);
    expect(files.every((f) => f.isEvicted), isTrue);
  });
}
