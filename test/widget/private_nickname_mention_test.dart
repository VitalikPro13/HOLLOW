// A nickname we gave someone is ours alone ("Only you see it."): the mention picker
// shows it, but what lands in the composer, and so goes to the whole server, is the
// name everyone knows. Both composers, desktop and phone.
import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/peer_id_label.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Every FFI call stays pending, so the composer sits over a loading channel.
class _PendingApi implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

class _Profiles extends ProfileNotifier {
  _Profiles(this.name);
  final String name;

  @override
  Map<String, storage_api.UserProfile> build() => {
        if (name.isNotEmpty)
          kFriendPeerId1: storage_api.UserProfile(
            peerId: kFriendPeerId1,
            displayName: name,
            status: '',
            aboutMe: '',
            updatedAt: 0,
            twitchUsername: '',
            showcaseBoard: '',
            avatarFrame: '',
            avatarAnim: '',
            bannerAnim: '',
            supportCreds: '',
            nameColor: '',
            background: '',
          ),
      };
}

/// Types "@bo" over a server whose one other member we call Boss, picks him, and
/// returns what the composer then holds.
Future<String> _mentionBoss(WidgetTester tester, Widget chat, Size size,
    {String profileName = '', String serverNickname = ''}) async {
  setLocalNicknamesRef(const {kFriendPeerId1: 'Boss'});
  addTearDown(() => setLocalNicknamesRef(const {}));
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(extra: [
      selectedServerProvider.overrideWith((_) => kServerId1),
      selectedChannelProvider.overrideWith((_) => kChannelId1),
      profileProvider.overrideWith(() => _Profiles(profileName)),
      serverMembersProvider(kServerId1).overrideWith((_) async => [
            crdt_api.MemberFfi(
              peerId: kFriendPeerId1,
              displayName: '',
              role: 'member',
              nickname: serverNickname,
              twitchUsername: '',
              labels: const [],
            ),
          ]),
    ]),
    child: MaterialApp(
        theme: HollowThemeData.dark(), home: Scaffold(body: chat)),
  ));
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 400));
  final composer = find.byType(EditableText).last;
  await tester.enterText(
      composer, serverNickname.isEmpty ? '@bo' : '@${serverNickname[0]}');
  await tester.pump();
  await tester.tap(
      find.text(serverNickname.isEmpty ? 'Boss' : serverNickname).first);
  await tester.pump();
  final text = tester.widget<EditableText>(composer).controller.text;
  await tester.pump(const Duration(seconds: 2));
  return text;
}

void main() {
  setUpAll(() {
    RustLib.initMock(api: _PendingApi());
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });

  const desktop = ChannelChatPane(
      serverId: kServerId1, channelId: kChannelId1, channelName: 'general');
  const phone = MobileChatRoute(
      serverId: kServerId1, channelId: kChannelId1, channelName: 'general');
  for (final (name, chat, size) in [
    ('desktop', desktop, const Size(1280, 800)),
    ('phone', phone, const Size(400, 800)),
  ]) {
    testWidgets('$name: picking a member writes their profile name',
        (tester) async {
      expect(
          await _mentionBoss(tester, chat, size, profileName: 'Alice Smith'),
          '@Alice Smith ');
    });

    testWidgets('$name: their server nickname first, as everyone there sees it',
        (tester) async {
      expect(
          await _mentionBoss(tester, chat, size,
              profileName: 'Alice Smith', serverNickname: 'Chief'),
          '@Chief ');
    });

    testWidgets('$name: someone with no name is written by their short id',
        (tester) async {
      expect(await _mentionBoss(tester, chat, size),
          '@${shortPeerLabel(kFriendPeerId1)} ');
    });
  }
}
