/// Issue #181 review: a composer deletes a voice recording only once the node
/// has read it (the FFI says so), and a genuine voice note is never vaulted,
/// since its sender keeps it whole and nothing plays one from the vault.
library;

import 'dart:io';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart'
    show kVoiceNoteMaxBytes;
import 'package:hollow/src/rust/frb_generated.dart';

class _Api implements RustLibApi {
  final List<String> sent = [];
  final List<String> vaulted = [];
  Object read = true;

  @override
  Future<bool> crateApiNetworkSendFile({
    String? peerId,
    String? serverId,
    String? channelId,
    required String filePath,
    required String messageId,
    required String messageText,
    dynamic vthumb,
    int? overrideWidth,
    int? overrideHeight,
    bool? isVoice,
    dynamic posterBytes,
    String? album,
  }) async {
    sent.add(filePath);
    final r = read;
    if (r is bool) return r;
    throw r;
  }

  @override
  Future<String> crateApiCrdtVaultUploadFile({
    required String serverId,
    required String channelId,
    required String filePath,
    required String messageId,
  }) async {
    vaulted.add(filePath);
    return 'cid';
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

/// A sparse file of [size] bytes named [name] in [dir].
String _file(Directory dir, String name, int size) {
  final f = File('${dir.path}/$name');
  final raf = f.openSync(mode: FileMode.write);
  raf.setPositionSync(size - 1);
  raf.writeByteSync(0);
  raf.closeSync();
  return f.path;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  late Directory dir;
  late ProviderContainer c;

  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    dir = Directory.systemTemp.createTempSync('hollow_voice_read');
    c = ProviderContainer();
    api
      ..sent.clear()
      ..vaulted.clear()
      ..read = true;
  });
  tearDown(() {
    c.dispose();
    dir.deleteSync(recursive: true);
  });

  Future<bool> send(String path, {bool voice = false, int members = 0}) =>
      c.read(fileTransferProvider.notifier).sendFile(
            serverId: members > 0 ? 'server' : null,
            channelId: members > 0 ? 'channel' : null,
            peerId: members > 0 ? null : 'friend',
            filePath: path,
            messageId: 'm1',
            memberCount: members,
            isVoice: voice,
          );

  group('the read verdict', () {
    test('a file the node read may be deleted', () async {
      expect(await send(_file(dir, 'voice_1_a.ogg', 2000), voice: true), isTrue);
    });

    test('a file the node has not read yet is kept', () async {
      api.read = false;
      expect(await send(_file(dir, 'voice_1_a.ogg', 2000), voice: true), isFalse);
    });

    test('a send that failed keeps the file', () async {
      api.read = 'Node is not running';
      expect(await send(_file(dir, 'voice_1_a.ogg', 2000), voice: true), isFalse);
    });
  });

  group('the vault on a server of six', () {
    test('a genuine voice note is never vaulted', () async {
      final path = _file(dir, 'voice_1_a.ogg', 2000);
      await send(path, voice: true, members: 6);
      expect(api.sent, [path]);
      expect(api.vaulted, isEmpty);
    });

    test('a voice note Rust does not keep whole is vaulted', () async {
      // Over the voice-note cap Rust's is_voice_note_exempt says no and keeps no
      // copy, so the vault is its only holder.
      final path = _file(dir, 'voice_1_a.ogg', kVoiceNoteMaxBytes + 1);
      await send(path, voice: true, members: 6);
      expect(api.vaulted, [path]);
    });

    test('an unflagged ogg is vaulted', () async {
      final path = _file(dir, 'voice_1_a.ogg', 2000);
      await send(path, members: 6);
      expect(api.vaulted, [path]);
    });

    test('any other file is vaulted', () async {
      final path = _file(dir, 'notes.txt', 2000);
      await send(path, members: 6);
      expect(api.vaulted, [path]);
    });
  });

  group('every composer deletes a recording only once it is read', () {
    String src(String p) => File(p).readAsStringSync().replaceAll('\r\n', '\n');

    for (final pane in [
      'lib/src/ui/chat/chat_pane.dart',
      'lib/src/ui/chat/channel_chat_pane.dart',
    ]) {
      test(pane, () {
        final s = src(pane);
        expect(s, contains('final read = await ref.read(fileTransferProvider.notifier).sendFile('));
        final deletes = RegExp(r'if \((.*)\) \{\n\s*try \{ await File\(item\.path\)\.delete\(\);')
            .allMatches(s)
            .toList();
        expect(deletes, hasLength(1));
        expect(deletes.single.group(1), startsWith('read && '));
      });
    }

    test('lib/src/ui/mobile/mobile_chat_route.dart', () {
      final s = src('lib/src/ui/mobile/mobile_chat_route.dart');
      final at = s.indexOf('Future<void> _stageVoiceMessage(');
      final body = s.substring(at, s.indexOf('\n  }\n', at));
      expect(body, contains('final read = await _sendFiles('));
      final after = body.substring(body.indexOf('final read = await _sendFiles('));
      expect(after, contains('if (read) {\n      try { await file.delete(); }'));
      expect(RegExp(r'file\.delete\(\)').allMatches(after), hasLength(1));
      expect(s, contains('if (!read) unread++;'));
      expect(s, contains('return outcome.failed == 0 && unread == 0;'));
    });
  });
}
