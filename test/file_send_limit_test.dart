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
}
