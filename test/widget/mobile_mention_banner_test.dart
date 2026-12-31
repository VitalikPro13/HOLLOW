// A phone sitting in one channel of a server hears a post in ANOTHER channel
// of that server through the in-chat banner, end to end: the live event, the
// notification gate and `MobileInChatBanner` on the open channel page. The
// banner follows the channel's level (a never-set server notifies mentions
// only, a muted channel nothing), skips blocked senders, and leaves a phone
// that is not in the foreground to the OS notification.
import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_channels.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_navigation.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Every FFI call stays pending, so pages sit in their loading states.
class _PendingApi implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

/// A phone's notification surfaces, recorded instead of posted.
class _PhoneSink extends OsNotificationSink {
  final channelBanners = <String>[];

  @override
  bool get isMobile => true;

  @override
  Future<void> mobileChannel({
    required String serverId,
    required String channelId,
    required String serverName,
    required String channelName,
    required String senderName,
    required String messageId,
    required String text,
  }) async =>
      channelBanners.add(text);

  /// What the OS shows while App Lock may be on (here: protection unknown).
  @override
  Future<void> hidden() async => channelBanners.add('(hidden)');
}

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => testServers;
}

const _myName = 'Vitalii';

class _Profiles extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() => {
        kLocalPeerId: const storage_api.UserProfile(
          peerId: kLocalPeerId,
          displayName: _myName,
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
  _Levels(this.initial);
  final NotificationSettingsState initial;

  @override
  NotificationSettingsState build() => initial;
}

class _Blocked extends BlockedUsersNotifier {
  _Blocked(this.initial);
  final Set<String> initial;

  @override
  Set<String> build() => initial;
}

final _entries = <MobileChannelEntry>[
  MobileChannelRowEntry(testChannels[kChannelId1]!, null),
  MobileChannelRowEntry(testChannels[kChannelId2]!, null),
];

late _PhoneSink _sink;
late WidgetTester _tester;

BuildContext get _shell =>
    _tester.element(find.text('shell', skipOffstage: false));

ProviderContainer get _container => ProviderScope.containerOf(_shell);

Future<void> _settle(WidgetTester tester) async {
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 400));
  await tester.pump(const Duration(milliseconds: 400));
}

/// The phone with #general of the test server open.
Future<void> _sitInGeneral(
  WidgetTester tester, {
  NotificationSettingsState levels = const NotificationSettingsState(),
  Set<String> blocked = const {},
}) async {
  _tester = tester;
  tester.view.physicalSize = const Size(400, 800);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  _sink = _PhoneSink();
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(extra: [
      serverListProvider.overrideWith(_Servers.new),
      mobileServerChannelsProvider
          .overrideWith((ref, serverId) async => _entries),
      serverChannelsProvider.overrideWith((ref, serverId) async =>
          serverId == kServerId1 ? testChannels : const {}),
      serverMembersProvider.overrideWith((ref, serverId) async => const []),
      myPermissionsProvider.overrideWith((ref, serverId) async => 0),
      myRoleProvider.overrideWith((ref, serverId) async => 'member'),
      serverListLoadStateProvider
          .overrideWith((_) => (loaded: true, error: null)),
      osNotificationSinkProvider.overrideWithValue(_sink),
      profileProvider.overrideWith(_Profiles.new),
      notificationSettingsProvider.overrideWith(() => _Levels(levels)),
      blockedUsersProvider.overrideWith(() => _Blocked(blocked)),
    ]),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: const Scaffold(body: Text('shell')),
    ),
  ));
  unawaited(openMobileChannelOn(
      Navigator.of(_shell, rootNavigator: true),
      serverId: kServerId1,
      channelId: kChannelId1,
      channelName: 'general'));
  await _settle(tester);
  expect(find.byType(MobileChatRoute), findsOneWidget);
}

/// A live post in #random, the OTHER channel.
Future<void> _postInRandom(WidgetTester tester, String mid, String text,
    {String from = kFriendPeerId1}) async {
  _container.read(eventStreamProvider.notifier).debugDispatch(
      NetworkEvent.channelMessageReceived(
          serverId: kServerId1,
          channelId: kChannelId2,
          fromPeer: from,
          text: text,
          timestamp: DateTime.now().millisecondsSinceEpoch,
          messageId: mid,
          replyToMid: '',
          // Stands in for Rust's verdict: every mention here opens its post.
          mentionsMe: text.startsWith('@'),
          duplicate: false,
          isOwn: false));
  await _settle(tester);
}

final _randomBanner = find.text('Test Server > #random');

/// The banner's countdown runs out, so no timer outlives the test.
Future<void> _drain(WidgetTester tester) async {
  await tester.pump(const Duration(seconds: 6));
  await _settle(tester);
}

void main() {
  setUpAll(() {
    RustLib.initMock(api: _PendingApi());
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });

  testWidgets('a mention in another channel shows the banner over the open one',
      (tester) async {
    await _sitInGeneral(tester);
    await _postInRandom(tester, 'm1', '@$_myName look here');
    expect(_randomBanner, findsOneWidget);
    expect(find.textContaining('look here', findRichText: true),
        findsOneWidget);
    expect(_sink.channelBanners, isEmpty, reason: 'one surface per message');
    await _drain(tester);
    expect(_randomBanner, findsNothing, reason: 'the countdown dismisses it');
  });

  testWidgets('@everyone in another channel shows the banner', (tester) async {
    await _sitInGeneral(tester);
    await _postInRandom(tester, 'e1', '@everyone standup');
    expect(_randomBanner, findsOneWidget);
    await _drain(tester);
  });

  testWidgets('a plain post of a never-set server shows no banner',
      (tester) async {
    await _sitInGeneral(tester);
    await _postInRandom(tester, 'p1', 'just chatting');
    expect(_randomBanner, findsNothing);
    expect(_container.read(systemNotificationProvider), isEmpty);
  });

  testWidgets('"All messages" shows a plain post too', (tester) async {
    await _sitInGeneral(tester,
        levels: const NotificationSettingsState(
            serverLevels: {kServerId1: NotificationLevel.all}));
    await _postInRandom(tester, 'p2', 'just chatting');
    expect(_randomBanner, findsOneWidget);
    await _drain(tester);
  });

  testWidgets('a muted channel stays silent, mention or not', (tester) async {
    await _sitInGeneral(tester,
        levels: const NotificationSettingsState(channelOverrides: {
          '$kServerId1:$kChannelId2': ChannelNotificationLevel.nothing,
        }));
    await _postInRandom(tester, 'q1', '@$_myName look here');
    await _postInRandom(tester, 'q2', '@everyone standup');
    expect(_randomBanner, findsNothing);
    expect(_container.read(systemNotificationProvider), isEmpty);
    expect(_sink.channelBanners, isEmpty);
  });

  testWidgets('a post in the open channel itself raises no banner',
      (tester) async {
    await _sitInGeneral(tester);
    _container.read(eventStreamProvider.notifier).debugDispatch(
        NetworkEvent.channelMessageReceived(
            serverId: kServerId1,
            channelId: kChannelId1,
            fromPeer: kFriendPeerId1,
            text: '@$_myName right here',
            timestamp: DateTime.now().millisecondsSinceEpoch,
            messageId: 'g1',
            replyToMid: '',
            mentionsMe: true,
            duplicate: false,
            isOwn: false));
    await _settle(tester);
    expect(find.text('Test Server > #general'), findsNothing);
    await _drain(tester);
  });

  testWidgets('a blocked sender raises no banner', (tester) async {
    await _sitInGeneral(tester, blocked: {kFriendPeerId1});
    await _postInRandom(tester, 'b1', '@$_myName look here');
    expect(_randomBanner, findsNothing);
    expect(_container.read(systemNotificationProvider), isEmpty);
  });

  // iOS reports `inactive` while a system alert covers the app (a fleet
  // simulator's unanswered notification prompt keeps it there for good): the
  // in-app banner is skipped and the OS notification carries the mention.
  testWidgets('a phone not in the foreground gets the OS notification instead',
      (tester) async {
    await _sitInGeneral(tester);
    _container.read(appLifecycleProvider.notifier).state =
        AppLifecycleState.inactive;
    await _postInRandom(tester, 'i1', '@$_myName look here');
    expect(_randomBanner, findsNothing);
    expect(_sink.channelBanners, ['(hidden)'],
        reason: 'the OS notification, neutral while protection is unknown');
  });
}
