// Which posts are highlighted as mentions, and how many an unread recount
// finds, is Rust's verdict (node/mentions.rs), never a search in the text here:
// "@Alex Smith" holds "@Alex" and is not Alex. A post is judged once, however
// often the chat rebuilds.
import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/chat/channel_message_bubble.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Answers for Rust: a post mentions us when it is in [mentions].
class _Api implements RustLibApi {
  final mentions = <storage_api.ShownPost>{};
  final judged = <List<storage_api.ShownPost>>[];
  final counted = <(String, String, List<storage_api.ChannelSeen>)>[];
  Object? failure;

  void reset() {
    mentions.clear();
    judged.clear();
    counted.clear();
    failure = null;
  }

  @override
  Future<List<bool>> crateApiStoragePostsMentionMe(
      {required String serverId,
      required String localMaster,
      required List<storage_api.ShownPost> posts}) async {
    expect((serverId, localMaster), (kServerId1, kLocalPeerId));
    judged.add(posts);
    if (failure != null) throw failure!;
    return [for (final p in posts) mentions.contains(p)];
  }

  @override
  Future<List<storage_api.UnreadMentionCount>>
      crateApiStorageCountUnreadChannelsWithMentions(
          {required String serverId,
          required String localMaster,
          required List<storage_api.ChannelSeen> channels}) async {
    counted.add((serverId, localMaster, channels));
    return [
      for (final c in channels)
        storage_api.UnreadMentionCount(
            total: 10 + channels.indexOf(c), mentions: 1 + channels.indexOf(c)),
    ];
  }

  @override
  Future<List<storage_api.SettingEntry>> crateApiStorageLoadSettingsWithPrefix(
          {required String prefix}) async =>
      const [storage_api.SettingEntry(key: 'seen:ch:srv:b', value: 'b7')];

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessages(
              {required String serverId,
              required String channelId,
              required int limit}) async =>
          const [];

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

class _Profiles extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() => const {};

  void rename(String peerId, String name) => state = {
        ...state,
        peerId: storage_api.UserProfile(
          peerId: peerId,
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

class _Levels extends NotificationSettingsNotifier {
  @override
  NotificationSettingsState build() =>
      const NotificationSettingsState(serverLevels: {
        'srv': NotificationLevel.all
      }, channelOverrides: {
        'srv:b': ChannelNotificationLevel.mentions,
        'srv:c': ChannelNotificationLevel.nothing,
      });
}

class _Chats extends ChannelChatNotifier {
  @override
  Map<String, List<ChannelChatMessage>> build() =>
      {'$kServerId1:$kChannelId1': _posts};
}

var _posts = <ChannelChatMessage>[];

ChannelChatMessage _post(String mid, String text,
        {bool isMe = false, String? reply}) =>
    ChannelChatMessage(
      senderId: isMe ? kLocalPeerId : kFriendPeerId1,
      text: text,
      isMe: isMe,
      messageId: mid,
      replyToMid: reply,
      timestamp: DateTime.utc(2026, 12, 17),
    );

void main() {
  final api = _Api();
  final nicknames = StateProvider<Map<String, String>>((_) => const {});
  setUpAll(() {
    RustLib.initMock(api: api);
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });
  setUp(api.reset);

  const desktop = ChannelChatPane(
      serverId: kServerId1, channelId: kChannelId1, channelName: 'general');
  const phone = MobileChatRoute(
      serverId: kServerId1, channelId: kChannelId1, channelName: 'general');

  Future<ProviderContainer> pump(WidgetTester tester,
      {Widget chat = desktop, Size size = const Size(1280, 1600)}) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        selectedServerProvider.overrideWith((_) => kServerId1),
        selectedChannelProvider.overrideWith((_) => kChannelId1),
        channelChatProvider.overrideWith(_Chats.new),
        profileProvider.overrideWith(_Profiles.new),
        serverNicknamesProvider.overrideWith((ref, _) => ref.watch(nicknames)),
      ]),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(body: chat),
      ),
    ));
    for (var i = 0; i < 4; i++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    return ProviderScope.containerOf(tester.element(find.byWidget(chat)));
  }

  Set<String> highlighted(WidgetTester tester) => {
        for (final b in tester.widgetList<ChannelMessageBubble>(
            find.byType(ChannelMessageBubble, skipOffstage: false)))
          if (b.isMentioned) b.message.messageId!,
      };

  for (final (name, chat, size) in [
    ('desktop', desktop as Widget, const Size(1280, 1600)),
    ('phone', phone as Widget, const Size(400, 1600)),
  ]) {
  testWidgets('$name: the highlight is the verdict, asked for once per post',
      (tester) async {
    _posts = [
      _post('plain', 'hello'),
      _post('smith', '@Alex Smith hi @everybody'),
      _post('me', '@Alex hi'),
      _post('all', '@everyone'),
      _post('mine', '@everyone', isMe: true),
      _post('answer', 'yes', reply: 'mine'),
      _post('other', 'yes', reply: 'smith'),
    ];
    api.mentions.addAll(const [
      storage_api.ShownPost(text: '@Alex hi'),
      storage_api.ShownPost(text: '@everyone'),
      storage_api.ShownPost(text: 'yes', replyToMid: 'mine'),
      storage_api.ShownPost(text: '@Alex hi, edited'),
    ]);
    final c = await pump(tester, chat: chat, size: size);
    expect(
        tester
            .widgetList(find.byType(ChannelMessageBubble, skipOffstage: false))
            .length,
        _posts.length);
    final washed = tester.widgetList<AnimatedContainer>(find.descendant(
        of: find.byType(ChannelMessageBubble),
        matching: find.byType(AnimatedContainer)));
    expect(washed.where((w) => w.decoration != null), hasLength(3));
    expect(highlighted(tester), {'me', 'all', 'answer'});
    expect(api.judged, hasLength(1), reason: 'one call for the whole chat');
    expect(
        api.judged.single.map((p) => p.text),
        isNot(contains('hello')),
        reason: 'a post with no @ that answers nothing is not asked about');

    for (var i = 0; i < 5; i++) {
      tester.element(find.byWidget(chat)).markNeedsBuild();
      await tester.pump(const Duration(milliseconds: 20));
    }
    expect(api.judged, hasLength(1), reason: 'a rebuild asks nothing');

    c.read(channelChatProvider.notifier).applyEdit(
        kServerId1, kChannelId1, 'smith', '@Alex hi, edited', 1);
    await tester.pump();
    await tester.pump();
    expect(api.judged, hasLength(2));
    expect(api.judged.last.single.text, '@Alex hi, edited');
    expect(highlighted(tester), {'me', 'all', 'answer', 'smith'});
    await tester.pump(const Duration(seconds: 2));
  });
  }

  testWidgets('a nickname change judges the posts again, marks kept meanwhile',
      (tester) async {
    _posts = [_post('old', '@Alex hi'), _post('new', '@Lex hi')];
    api.mentions.add(const storage_api.ShownPost(text: '@Alex hi'));
    final c = await pump(tester);
    expect(highlighted(tester), {'old'});

    api.mentions.add(const storage_api.ShownPost(text: '@Lex hi'));
    c.read(nicknames.notifier).state = {kLocalPeerId: 'Lex'};
    // The listener runs on the read; the answer needs a turn of its own.
    c.read(serverNicknamesProvider(kServerId1));
    expect(highlighted(tester), {'old'});
    await tester.pump();
    await tester.pump();
    expect(api.judged, hasLength(2));
    expect(highlighted(tester), {'old', 'new'});

    // The same names again change nothing.
    c.read(nicknames.notifier).state = {kLocalPeerId: 'Lex'};
    await tester.pump();
    await tester.pump();
    expect(api.judged, hasLength(2));
  });

  testWidgets('our new profile name judges the posts again, nobody else\'s does',
      (tester) async {
    _posts = [_post('lex', '@Lex hi')];
    final c = await pump(tester);
    final profiles = c.read(profileProvider.notifier) as _Profiles;
    expect(api.judged, hasLength(1));

    profiles.rename(kFriendPeerId1, 'Lex');
    await tester.pump();
    await tester.pump();
    expect(tester.takeException(), isNull);
    expect(api.judged, hasLength(1));

    api.mentions.add(const storage_api.ShownPost(text: '@Lex hi'));
    profiles.rename(kLocalPeerId, 'Lex');
    await tester.pump();
    await tester.pump();
    expect(tester.takeException(), isNull);
    expect(api.judged, hasLength(2));
    expect(highlighted(tester), {'lex'});
  });

  testWidgets('a verdict that did not come is asked for again', (tester) async {
    _posts = [_post('me', '@Alex hi')];
    api.mentions.add(const storage_api.ShownPost(text: '@Alex hi'));
    api.failure = Exception('Message store is not open');
    await pump(tester);
    expect(highlighted(tester), isEmpty);
    api.failure = null;
    tester.element(find.byType(ChannelChatPane)).markNeedsBuild();
    await tester.pump();
    await tester.pump();
    expect(highlighted(tester), {'me'});
  });

  test('a recount asks Rust once per server and shows what each level counts',
      () async {
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      unreadProvider.overrideWith(UnreadNotifier.new),
      notificationSettingsProvider.overrideWith(_Levels.new),
    ]));
    addTearDown(c.dispose);
    final unread = c.read(unreadProvider.notifier);
    await unread.loadAll({
      'srv': ['a', 'b', 'c']
    }, const []);
    final (server, me, channels) = api.counted.single;
    expect((server, me), ('srv', kLocalPeerId));
    expect(channels, const [
      storage_api.ChannelSeen(channelId: 'a'),
      storage_api.ChannelSeen(channelId: 'b', lastSeenMessageId: 'b7'),
    ], reason: 'a muted channel is not counted');
    expect(c.read(unreadProvider).channelUnreadCounts, {'srv:a': 10, 'srv:b': 2});
    expect(c.read(unreadProvider).channelMentionCounts, {'srv:a': 1, 'srv:b': 2},
        reason: 'the "@" badge is back after a restart');

    await unread.recomputeServerUnread('srv', ['b', 'c', 'a']);
    expect(api.counted, hasLength(2));
    expect(api.counted.last.$3.map((ch) => (ch.channelId, ch.lastSeenMessageId)),
        [('b', 'b7'), ('a', null)]);
    expect(c.read(unreadProvider).channelMentionCounts, {'srv:b': 2, 'srv:a': 2},
        reason: 'a recount keeps the higher of the two');
  });
}
