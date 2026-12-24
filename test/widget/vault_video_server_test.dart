/// A vaulted video asks the vault of its OWN message's server, whatever server is
/// selected: in a split the left chat asked the right pane's server.
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/network.dart' show VideoThumbRef;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/album_bubble.dart';
import 'package:hollow/src/ui/chat/channel_message_bubble.dart';
import 'package:hollow/src/ui/dialogs/message_proof_dialog.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:visibility_detector/visibility_detector.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _own = kServerId1;
const _selected = kServerId2;

class _Vault implements RustLibApi {
  final asked = <String>[];

  @override
  Future<String> crateApiCrdtVaultDownloadFile(
      {required String serverId, required String contentId}) async {
    asked.add('$serverId/$contentId');
    throw 'nobody is online';
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

void main() {
  final vault = _Vault();
  setUpAll(() => RustLib.initMock(api: vault));
  setUp(() {
    vault.asked.clear();
    VisibilityDetectorController.instance.updateInterval = Duration.zero;
  });

  final clip = FileAttachment(
    fileId: 'f1',
    fileName: 'poster.webp',
    fileExt: 'webp',
    mimeType: 'image/webp',
    sizeBytes: 10,
    isImage: true,
    width: 320,
    height: 180,
    totalChunks: 1,
    isComplete: true,
    videoThumb: VideoThumbRef(
        cid: 'cid', name: 'holiday.mp4', size: BigInt.from(1000), ext: 'mp4', durMs: 0),
  );
  final message = ChannelChatMessage(
    senderId: 'p_nova',
    text: '',
    isMe: false,
    timestamp: DateTime(2026, 12, 1),
    messageId: 'm1',
    fileAttachment: clip,
  );

  Future<void> play(WidgetTester tester, Widget child) async {
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(
          extra: [selectedServerProvider.overrideWith((_) => _selected)]),
      child: MaterialApp(
          theme: HollowThemeData.dark(), home: Scaffold(body: child)),
    ));
    await tester.pump(const Duration(milliseconds: 400));
    if (find.text('Details').evaluate().isNotEmpty) {
      await tester.tap(find.text('Details'));
      await tester.pump(const Duration(milliseconds: 400));
    }
    await tester.tap(find.byIcon(LucideIcons.play).first);
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  }

  testWidgets('in a message', (tester) async {
    await play(tester,
        ChannelMessageBubble(message: message, serverId: _own, showHeader: true));
    expect(vault.asked, ['$_own/cid']);
  });

  testWidgets('alone in an album', (tester) async {
    await play(
        tester,
        ChannelMessageBubble(
            message: message,
            serverId: _own,
            showHeader: true,
            album: channelAlbumItems([message], identityOf: (id) => id)));
    expect(vault.asked, ['$_own/cid']);
  });

  testWidgets("in a message's own details, which open above both panes",
      (tester) async {
    await play(
        tester,
        Builder(
          builder: (context) => TextButton(
            onPressed: () => showMessageProofDialog(
                context,
                MessageProofData(
                  senderPeerId: 'p_nova',
                  senderDisplayName: 'Nova',
                  text: '',
                  timestampMs: 1,
                  messageId: 'm1',
                  context: '$_own:c1',
                  msgType: 'ch',
                  fileAttachment: clip,
                )),
            child: const Text('Details'),
          ),
        ));
    expect(vault.asked, ['$_own/cid']);
  });
}
