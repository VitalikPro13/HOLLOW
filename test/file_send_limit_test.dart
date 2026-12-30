/// Hollow Share is gone (Nov 2026), so a file over 34 MB has no lane: every
/// send site refuses it with one sentence, and the provider refuses it again
/// for any caller that skipped the composer's admit step.
library;

import 'dart:io';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';

/// A sparse file of [size] bytes: the length is real, the disk use is not.
File _fileOf(Directory dir, String name, int size) {
  final f = File('${dir.path}/$name');
  final raf = f.openSync(mode: FileMode.write);
  raf.setPositionSync(size - 1);
  raf.writeByteSync(0);
  raf.closeSync();
  return f;
}

void main() {
  late Directory dir;
  setUp(() => dir = Directory.systemTemp.createTempSync('hollow_send_limit'));
  tearDown(() => dir.deleteSync(recursive: true));

  test('the limit is 34 MB', () {
    expect(kMaxFileSendBytes, 34 * 1024 * 1024);
    expect(fileTooLargeToSend(kMaxFileSendBytes), isFalse);
    expect(fileTooLargeToSend(kMaxFileSendBytes + 1), isTrue);
  });

  test('sendFile refuses a file over the limit before any FFI call', () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final big = _fileOf(dir, 'movie.bin', kMaxFileSendBytes + 1);
    // RustLib is never initialised here, so any FFI call would throw a
    // StateError instead of the refusal.
    await expectLater(
      c.read(fileTransferProvider.notifier).sendFile(
            peerId: 'friend',
            filePath: big.path,
            messageId: 'm1',
          ),
      throwsA(isA<FriendlyException>().having(
          (e) => e.message, 'message', fileTooLargeNotice('movie.bin'))),
    );
    expect(c.read(fileTransferProvider), isEmpty,
        reason: 'a refused file leaves no sending row behind');
  });

  // Only a DM the staging routes sent to our storage node passes the
  // backstop; a channel file never does, whatever it is marked.
  test('a channel file over the limit is refused even marked for the node',
      () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final big = _fileOf(dir, 'clip.bin', kMaxFileSendBytes + 1);
    await expectLater(
      c.read(fileTransferProvider.notifier).sendFile(
            serverId: 's1',
            channelId: 'c1',
            filePath: big.path,
            messageId: 'm2',
            viaNode: true,
          ),
      throwsA(isA<FriendlyException>().having(
          (e) => e.message, 'message', fileTooLargeNotice('clip.bin'))),
    );
  });

  // The at-rest writer names a full disk in its own words (fix round 2, F1).
  test('a full disk in the writer\'s words reads as a full disk', () {
    expect(friendlyError('Failed to write chunk: the disk is full'),
        'Your disk is full. Free some space and try again.');
  });
}
