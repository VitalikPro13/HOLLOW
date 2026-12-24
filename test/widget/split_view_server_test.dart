/// Split view with a different server in each pane, driven through the real shell:
/// the right pane's channel and category menus act on the right pane's server, and
/// an edit hits the row that was pressed even when a channel above it is hidden.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/channel_layout.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/models/strip_item.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/composer_insert_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/layout_prefs_provider.dart';
import 'package:hollow/src/core/providers/layout_provider.dart';
import 'package:hollow/src/core/providers/selected_peer_provider.dart';
import 'package:hollow/src/core/providers/server_banner_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/providers/split_view_provider.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/identity.dart';
import 'package:hollow/src/rust/api/network.dart'
    show LinkPreviewRef, VideoThumbRef;
import 'package:hollow/src/rust/api/recovery.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/chat/chat_pane.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/components/profile_card_popup.dart';
import 'package:hollow/src/ui/dialogs/confirm_remove_friend.dart';
import 'package:hollow/src/ui/dialogs/profile_dialog.dart';
import 'package:hollow/src/ui/shell/home_dashboard.dart';
import 'package:hollow/src/ui/chat/chat_drop_zone.dart';
import 'package:hollow/src/ui/chat/staged_attachments.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';
import 'package:hollow/src/ui/shell/hollow_shell.dart';
import 'package:hollow/src/ui/shell/user_context_menu.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:visibility_detector/visibility_detector.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _a = kServerId1;
const _b = kServerId2;

/// The store behind the FFI: two servers whose channels and layouts share nothing.
/// Any other call never answers, so nothing fails or retries on a timer.
class _Store implements RustLibApi {
  final names = <String, Map<String, String>>{};
  final layouts = <String, List<Object>>{};

  /// Channels this device's person may manage and not see.
  final unseen = <String>{};

  /// Servers whose channel list or layout cannot be read.
  final unreadableChannels = <String>{};
  final unreadableLayouts = <String>{};

  /// Every layout write, in order: the server, then category names and channel ids.
  final writes = <String>[];
  final visibility = <(String, String, String)>[];

  /// Channels only an admin may post in, and channels that take media only.
  final readOnly = <String>{};
  final mediaOnly = <String>{};
  final voice = <String>{};

  /// Every post and typing notice that left: server, channel and text.
  final sent = <(String, String, String)>[];
  final typing = <(String, String)>[];

  /// Every vaulted video asked for: server and content id.
  final vault = <(String, String)>[];

  void reset() {
    names
      ..clear()
      ..[_a] = {'a1': 'general', 'a2': 'late', 'a3': 'photos'}
      ..[_b] = {'b1': 'books', 'b2': 'plays', 'b3': 'wine'};
    layouts
      ..clear()
      ..[_a] = ['Town', #a1, 'Night', #a2, 'Day', #a3]
      ..[_b] = ['Reading', #b1, #b2, 'Cellar', #b3];
    unseen.clear();
    unreadableChannels.clear();
    unreadableLayouts.clear();
    writes.clear();
    visibility.clear();
    readOnly.clear();
    mediaOnly.clear();
    voice.clear();
    sent.clear();
    typing.clear();
    vault.clear();
  }

  static String _id(Symbol s) => s.toString().split('"')[1];

  @override
  Future<List<crdt_api.ChannelFfi>> crateApiCrdtGetServerChannels(
      {required String serverId}) async {
    if (unreadableChannels.contains(serverId)) throw 'Message store is not open';
    return [
      for (final e in names[serverId]!.entries)
        crdt_api.ChannelFfi(
          nsfw: false,
          nsfwHidden: false,
          channelId: e.key,
          name: e.value,
          channelType: voice.contains(e.key) ? 'voice' : 'text',
          visibility: 'everyone',
          posting: 'everyone',
          slowMode: 0,
          mediaOnly: mediaOnly.contains(e.key),
          visibilityLabels: const [],
          postingLabels: const [],
          meCanSee: !unseen.contains(e.key),
          meCanPost: !readOnly.contains(e.key),
          chatOpen: true,
          voiceChat: 'server',
        ),
    ];
  }

  @override
  Future<String> crateApiCrdtGetChannelLayout({required String serverId}) async {
    if (unreadableLayouts.contains(serverId)) throw 'Message store is not open';
    return jsonEncode([
      for (final item in layouts[serverId]!)
        item is Symbol
            ? {'type': 'channel', 'channel_id': _id(item)}
            : {'type': 'category', 'name': item},
    ]);
  }

  @override
  Future<void> crateApiCrdtUpdateChannelLayout(
      {required String serverId, required String layoutJson}) async {
    final items = [
      for (final i in jsonDecode(layoutJson) as List)
        (i as Map)['type'] == 'channel'
            ? Symbol(i['channel_id'] as String)
            : i['name'] as String,
    ];
    writes.add('$serverId: '
        '${[for (final i in items) i is Symbol ? _id(i) : '$i'].join(' ')}');
    layouts[serverId] = items;
  }

  @override
  Future<String> crateApiCrdtCreateChannel(
      {required String serverId,
      required String name,
      String? category,
      required String channelType}) async {
    names[serverId]!['new'] = name;
    return 'new';
  }

  @override
  Future<void> crateApiCrdtSetChannelVisibility(
          {required String serverId,
          required String channelId,
          required String visibility}) async =>
      this.visibility.add((serverId, channelId, visibility));

  @override
  Future<String> crateApiCrdtVaultDownloadFile(
      {required String serverId, required String contentId}) async {
    vault.add((serverId, contentId));
    throw 'nobody is online';
  }

  @override
  String crateApiNetworkMintChannelMessageId(
          {required String serverId, required String channelId}) =>
      'mid-${sent.length}';

  @override
  Future<void> crateApiNetworkSendChannelMessage(
          {required String serverId,
          required String channelId,
          required String text,
          required String messageId,
          String? replyToMid,
          LinkPreviewRef? linkPreview}) async =>
      sent.add((serverId, channelId, text));

  @override
  Future<void> crateApiNetworkSendTypingIndicator(
          {required String serverId, required String channelId}) async =>
      typing.add((serverId, channelId));

  @override
  Future<bool> crateApiStorageHasIdentity() async => true;
  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async => null;
  @override
  Future<void> crateApiStorageMarkLinkThrowaway() async {}
  @override
  Future<IdentityInfo> crateApiIdentityUnlockIdentity({String? password}) async =>
      const IdentityInfo(peerId: 'me', devicePeerId: 'me-device');
  @override
  Future<bool> crateApiStorageSettleLinkThrowaway() async => false;
  @override
  Future<bool> crateApiStorageHasPendingWipe() async => false;
  @override
  Future<void> crateApiRecoverySettleRelink() async {}
  @override
  Future<void> crateApiIdentitySettleKeychainMove() async {}
  @override
  Future<bool> crateApiStorageHasPendingLink() async => false;
  @override
  Future<String?> crateApiRecoveryRelinkWelcome() async => null;
  @override
  Future<SetAsideWelcome?> crateApiRecoverySetAsideWelcome() async => null;
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

final class _NoProfiles extends IOOverrides {
  @override
  File createFile(String path) => path.endsWith('profiles.json') ||
          path.endsWith('identity.key') ||
          path.endsWith('custom_background.img')
      ? _Missing(path)
      : super.createFile(path);
}

class _Missing implements File {
  _Missing(this.path);
  @override
  final String path;
  @override
  bool existsSync() => false;
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => testServers;
  @override
  Future<void> loadFromDb() async {}

  /// What any change to a server does here: a new entry, equal or not.
  void touch(String serverId) =>
      state = {...state, serverId: state[serverId]!.copyWith()};
}

class _Strip extends ServerStripLayoutNotifier {
  @override
  List<StripItem> build() => const [
        ServerStripItem(serverId: _b),
        ServerStripItem(serverId: _a),
      ];
}

/// A vaulted video as the one post of each server's first channel.
class _Videos extends ChannelChatNotifier {
  @override
  Map<String, List<ChannelChatMessage>> build() => {
        for (final (server, channel) in [(_a, 'a1'), (_b, 'b1')])
          '$server:$channel': [
            ChannelChatMessage(
              senderId: 'p_nova',
              text: '',
              isMe: false,
              timestamp: DateTime(2026, 12, 1),
              messageId: 'm-$channel',
              fileAttachment: FileAttachment(
                fileId: 'f-$channel',
                fileName: 'poster.webp',
                fileExt: 'webp',
                mimeType: 'image/webp',
                sizeBytes: 10,
                isImage: true,
                totalChunks: 1,
                isComplete: true,
                videoThumb: VideoThumbRef(
                    cid: 'cid-$channel',
                    ext: 'mp4',
                    name: 'holiday.mp4',
                    size: BigInt.from(1000),
                    durMs: 0),
              ),
            ),
          ],
      };
}

/// The node's answer to a removal, held until the test lets it go.
class _Friends extends FriendsNotifier {
  final answer = Completer<void>();
  @override
  Map<String, FriendInfo> build() => testFriends;
  @override
  Future<void> removeFriend(String peerId) => answer.future;
}

class _Banners extends ServerBannerNotifier {
  @override
  Map<String, ServerBannerEntry> build() => const {};
  @override
  Future<void> loadBanner(String serverId) async {}
}

class _Dock extends LayoutModeNotifier {
  @override
  LayoutMode build() => LayoutMode.dock;
  @override
  Future<void> load() async {}
}

void main() {
  final store = _Store();
  setUpAll(() {
    RustLib.initMock(api: store);
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });
  setUp(() {
    store.reset();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (_) async => null);
  });

  Future<void> beat(WidgetTester t, [int n = 12]) async {
    for (var i = 0; i < n; i++) {
      await t.pump(const Duration(milliseconds: 50));
    }
  }

  /// The shell with [left] on the left (null = a direct message) and, once
  /// [split], server B on the right.
  Future<ProviderContainer> pumpShell(WidgetTester tester,
      {String? left = _a,
      bool split = true,
      Size size = const Size(2500, 900),
      List<Override> extra = const []}) async {
    IOOverrides.global = _NoProfiles();
    addTearDown(() => IOOverrides.global = null);
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1;
    tester.view.display.size = size;
    tester.view.display.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    addTearDown(tester.view.display.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        ageGateModeProvider.overrideWithValue(AgeGateMode.desktop),
        serverListProvider.overrideWith(_Servers.new),
        channelListProvider.overrideWith(ChannelListNotifier.new),
        serverStripLayoutProvider.overrideWith(_Strip.new),
        serverBannerProvider.overrideWith(_Banners.new),
        layoutModeProvider.overrideWith(_Dock.new),
        shopAvailableProvider.overrideWithValue(true),
        overallConnectionProvider
            .overrideWithValue(OverallConnection.connected),
        connectionStatusProvider.overrideWith(TestRelayStatus.new),
        myPermissionsProvider
            .overrideWith((ref, serverId) async => Permission.all),
        myRoleProvider.overrideWith((ref, serverId) async => 'owner'),
        serverLabelsProvider.overrideWith((ref, serverId) async => const []),
        selectedServerProvider.overrideWith((_) => _a),
        selectedChannelProvider.overrideWith((_) => 'a1'),
        ...extra,
      ]),
      child: MaterialApp(
        navigatorKey: hollowNavigatorKey,
        debugShowCheckedModeBanner: false,
        theme: HollowThemeData.dark(),
        home: const HollowShell(),
      ),
    ));
    await beat(tester);
    final c =
        ProviderScope.containerOf(tester.element(find.byType(HollowShell)));
    // The left server's list is read first either way: a person comes to a
    // direct message from a server, and its layout stays behind.
    await c.read(channelListProvider.notifier).loadForServer(_a);
    await c.read(channelLayoutProvider.notifier).loadForServer(_a);
    if (left == null) {
      c.read(channelListProvider.notifier).clear();
      c.read(selectedServerProvider.notifier).state = null;
      c.read(selectedChannelProvider.notifier).state = null;
      c.read(selectedPeerProvider.notifier).state = 'p_nova';
    }
    await beat(tester);
    if (split) {
      c.read(splitViewProvider.notifier).openSplit();
      c
          .read(splitViewProvider.notifier)
          .navigateRightToServer(_b, channelId: 'b1');
      await beat(tester);
    }
    return c;
  }

  /// Ends a test: out of the dock, whose chrome claim outlives an unmount, and
  /// past the shell's timers.
  Future<void> leave(WidgetTester tester) async {
    ProviderScope.containerOf(tester.element(find.byType(HollowShell)))
        .read(layoutModeProvider.notifier)
        .state = LayoutMode.classic;
    await tester.pump();
    await tester.pump(const Duration(seconds: 6));
  }

  Finder right(String text) => find.descendant(
      of: find.byType(ChannelSidebar).last, matching: find.text(text));

  Future<void> menu(WidgetTester t, Finder on, String row) async {
    final g = await t.startGesture(t.getCenter(on),
        kind: PointerDeviceKind.mouse, buttons: kSecondaryMouseButton);
    await g.up();
    await beat(t);
    await t.tap(find.text(row));
    await beat(t);
  }

  Future<void> rename(WidgetTester t, Finder category, String to) async {
    await menu(t, category, 'Rename category');
    await t.enterText(find.byType(EditableText).last, to);
    await t.tap(find.text('Rename').last);
    await beat(t);
  }

  for (final (what, left) in [('another server', _a), ('a direct message', null)]) {
    testWidgets('with $what on the left, renaming a category on the right keeps '
        "that server's own layout", (tester) async {
      final c = await pumpShell(tester, left: left);
      final layoutBefore = c.read(channelLayoutProvider);
      await rename(tester, right('Reading'), 'Shelf');
      expect(store.writes, [
        '$_b: Shelf b1 b2 Cellar b3',
      ]);
      expect(right('Shelf'), findsOneWidget, reason: 'drawn at once');
      expect(c.read(channelLayoutProvider), layoutBefore,
          reason: "the left server's layout is not the right pane's to change");
      await leave(tester);
    });
  }

  testWidgets('creating and deleting a category on the right keeps the rest',
      (tester) async {
    await pumpShell(tester);
    await menu(tester, right('Cellar'), 'Delete category');
    await tester.tap(find.text('Delete').last);
    await beat(tester);
    // Below the last channel: the list's own menu.
    final list = tester.getRect(find.byType(ChannelSidebar).last);
    final g = await tester.startGesture(list.bottomCenter - const Offset(0, 40),
        kind: PointerDeviceKind.mouse, buttons: kSecondaryMouseButton);
    await g.up();
    await beat(tester);
    await tester.tap(find.text('Create category'));
    await beat(tester);
    await tester.enterText(find.byType(EditableText).last, 'Attic');
    await tester.pump();
    await tester.tap(find.text('Create').last);
    await beat(tester);
    expect(store.writes, [
      '$_b: Reading b1 b2 b3',
      '$_b: Reading b1 b2 b3 Attic',
    ]);
    await leave(tester);
  });

  testWidgets('"Create channel here" on the right places it in that category',
      (tester) async {
    await pumpShell(tester);
    await menu(tester, right('Reading'), 'Create channel here');
    await tester.enterText(find.byType(EditableText).last, 'poems');
    await tester.pump();
    await tester.tap(find.text('Create').last);
    await beat(tester);
    expect(store.writes, [
      '$_b: Reading b1 b2 new Cellar b3',
    ]);
    await leave(tester);
  });

  testWidgets('a category on the right changes access on its own channels',
      (tester) async {
    await pumpShell(tester);
    await menu(tester, right('Reading'), 'Set access for all channels');
    await tester.tap(find.byType(HollowToggle).first);
    await beat(tester);
    await tester.tap(find.text('Admin+').first);
    await beat(tester);
    await tester.tap(find.text('Apply to 2'));
    await beat(tester);
    expect(store.visibility, [(_b, 'b1', 'admin'), (_b, 'b2', 'admin')]);
    await leave(tester);
  });

  testWidgets('the right list keeps its categories as another channel opens, '
      'and follows what others change', (tester) async {
    final c = await pumpShell(tester);
    await tester.tap(right('plays'));
    await beat(tester);
    expect(c.read(splitViewProvider).rightPane!.channelId, 'b2');
    expect(right('Reading'), findsOneWidget);
    store.names[_b]!['b4'] = 'tea';
    store.layouts[_b] = ['Library', #b1, #b2, #b3, #b4];
    (c.read(serverListProvider.notifier) as _Servers).touch(_b);
    await beat(tester);
    expect(right('Library'), findsOneWidget);
    expect(right('tea'), findsOneWidget);
    expect(right('Reading'), findsNothing);
    await leave(tester);
  });

  for (final (what, unreadable) in [
    ('channel list', () => store.unreadableChannels),
    ('layout', () => store.unreadableLayouts),
  ]) {
    testWidgets('with an unread $what a category edit writes nothing and says so',
        (tester) async {
      final c = await pumpShell(tester, split: false);
      unreadable().add(_b);
      c.read(splitViewProvider.notifier).openSplit();
      c
          .read(splitViewProvider.notifier)
          .navigateRightToServer(_b, channelId: 'b1');
      await beat(tester);
      final list = tester.getRect(find.byType(ChannelSidebar).last);
      final g = await tester.startGesture(
          list.bottomCenter - const Offset(0, 40),
          kind: PointerDeviceKind.mouse,
          buttons: kSecondaryMouseButton);
      await g.up();
      await beat(tester);
      await tester.tap(find.text('Create category'));
      await beat(tester);
      await tester.enterText(find.byType(EditableText).last, 'Attic');
      await tester.pump();
      await tester.tap(find.text('Create').last);
      await beat(tester);
      expect(store.writes, isEmpty);
      expect(find.textContaining("haven't loaded"), findsOneWidget);
      expect(find.text('Attic'), findsOneWidget, reason: 'the typed name stays');
      await tester.tap(find.text('Cancel'));
      await leave(tester);
    });
  }

  testWidgets('a channel you cannot see does not shift which category is edited',
      (tester) async {
    store.unseen.addAll({'a1', 'b1'});
    await pumpShell(tester);
    expect(find.text('general'), findsNothing);
    expect(right('books'), findsNothing);
    await rename(
        tester,
        find.descendant(
            of: find.byType(ChannelSidebar).first, matching: find.text('Night')),
        'Dusk');
    await rename(tester, right('Cellar'), 'Vault');
    expect(store.writes, [
      '$_a: Town a1 Dusk a2 Day a3',
      '$_b: Reading b1 b2 Vault b3',
    ]);
    await leave(tester);
  });

  testWidgets('the same server in both panes keeps an edit made on each side',
      (tester) async {
    store.names[_b] = {...store.names[_a]!};
    final c = await pumpShell(tester);
    c.read(splitViewProvider.notifier).navigateRightToServer(_a, channelId: 'a1');
    await beat(tester);
    await rename(
        tester,
        find.descendant(
            of: find.byType(ChannelSidebar).first, matching: find.text('Night')),
        'Dusk');
    (c.read(serverListProvider.notifier) as _Servers).touch(_a);
    await beat(tester);
    await rename(tester, right('Day'), 'Noon');
    expect(store.writes.last, '$_a: Town a1 Dusk a2 Noon a3');
    await leave(tester);
  });

  testWidgets('a split that closes under "Create channel here" is not an error', (tester) async {
    final c = await pumpShell(tester);
    await menu(tester, right('Reading'), 'Create channel here');
    await tester.enterText(find.byType(EditableText).last, 'poems');
    await tester.pump();
    c.read(splitViewProvider.notifier).closeSplit();
    await beat(tester);
    await tester.tap(find.text('Create').last);
    await beat(tester);
    final e = tester.takeException();
    expect(e, isNull);
    expect(store.names[_b]!.values, contains('poems'));
    expect(find.textContaining('created outside that category'), findsOneWidget);
    await leave(tester);
  });

  test('a channel of the server just selected stays out of the list still loaded, '
      'and out of what an edit writes', () {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final list = c.read(channelListProvider.notifier);
    list.setChannels({
      'a1': const ChannelInfo(channelId: 'a1', name: 'general')
    }, serverId: _a);
    c.read(channelLayoutProvider.notifier).setLayout('[]', serverId: _a);
    // A join finishes (`_openJoinedServer`): selected at once, its list still read.
    c.read(selectedServerProvider.notifier).state = _b;
    list.onChannelAdded(_b, 'b1', 'secret-plans');
    c.read(channelLayoutProvider.notifier)
        .mutate(_a, (l) => l..add(const CategoryItem('New')));
    expect(store.writes.single, '$_a: a1 New');
  });

  for (final (what, unreadable) in [
    ('channel list', () => store.unreadableChannels),
    ('layout', () => store.unreadableLayouts),
  ]) {
    testWidgets('trying again after a failed $what read works once it can be read',
        (tester) async {
      final c = await pumpShell(tester, split: false);
      unreadable().add(_b);
      c.read(splitViewProvider.notifier).openSplit();
      c.read(splitViewProvider.notifier).navigateRightToServer(_b, channelId: 'b1');
      await beat(tester);
      final list = tester.getRect(find.byType(ChannelSidebar).last);
      final g = await tester.startGesture(list.bottomCenter - const Offset(0, 40),
          kind: PointerDeviceKind.mouse, buttons: kSecondaryMouseButton);
      await g.up();
      await beat(tester);
      await tester.tap(find.text('Create category'));
      await beat(tester);
      await tester.enterText(find.byType(EditableText).last, 'Attic');
      await tester.pump();
      await tester.tap(find.text('Create').last);
      await beat(tester);
      expect(find.textContaining("haven't loaded"), findsOneWidget);
      unreadable().clear();
      // The first press reads it again, the second one writes.
      for (var i = 0; i < 2; i++) {
        await tester.pump(const Duration(seconds: 5));
        await tester.tap(find.text('Create').last);
        await beat(tester);
      }
      final wrote = [...store.writes];
      await leave(tester);
      expect(wrote, hasLength(1));
    });
  }

  /// A row's own context and ref, as the menu's callers have them.
  void openUserMenu(Element row, String serverId) {
    WidgetRef? ref;
    row.visitAncestorElements((e) {
      if (e is WidgetRef) ref = e as WidgetRef;
      return ref == null;
    });
    showUserContextMenu(
        context: row,
        ref: ref!,
        peerId: 'p_nova',
        serverId: serverId,
        anchor: const Offset(600, 300));
  }

  for (final (what, scope, row) in <(String, String, Finder Function())>[
    (
      'the right chat',
      ComposerInsert.channelScope(_b, 'b1'),
      () => find
          .descendant(
              of: find.byType(ChannelChatPane).last,
              matching: find.byType(EditableText))
          .last
    ),
    ('the right list', ComposerInsert.channelScope(_b, 'b1'), () => right('books')),
    (
      'the left chat',
      ComposerInsert.channelScope(_a, 'a1'),
      () => find
          .descendant(
              of: find.byType(ChannelChatPane).first,
              matching: find.byType(EditableText))
          .last
    ),
  ]) {
    testWidgets('Mention from $what types into that pane', (tester) async {
      final c = await pumpShell(tester);
      openUserMenu(tester.element(row()), scope.split(':').first);
      await beat(tester);
      await tester.tap(find.text('Mention'));
      await beat(tester);
      expect(c.read(composerInsertProvider)?.scope, scope);
      await leave(tester);
    });
  }

  testWidgets('Message from the left chat opens in the left pane',
      (tester) async {
    final c = await pumpShell(tester);
    c.read(splitViewProvider.notifier).setFocus(0);
    await beat(tester);
    openUserMenu(
        tester.element(find
            .descendant(
                of: find.byType(ChannelChatPane).first,
                matching: find.byType(EditableText))
            .last),
        _a);
    await beat(tester);
    await tester.tap(find.text('Message'));
    await beat(tester);
    expect(c.read(selectedPeerProvider), 'p_nova');
    expect(c.read(splitViewProvider).rightPane!.channelId, 'b1');
    expect(tester.widget<ChatPane>(find.byType(ChatPane)).splitPaneIndex, 0);
    await leave(tester);
  });

  testWidgets("Mention in a meeting's chat types there, with nothing selected",
      (tester) async {
    late BuildContext context;
    late WidgetRef ref;
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: const Scaffold(
            body: ChannelChatPane(
                serverId: 'conf:abc', channelId: 'chat', channelName: 'chat')),
      ),
    ));
    await beat(tester);
    tester
        .element(find.byType(EditableText).last)
        .visitAncestorElements((e) {
      if (e is! WidgetRef) return true;
      context = e;
      ref = e as WidgetRef;
      return false;
    });
    expect(ref.read(selectedServerProvider), isNull, reason: 'control');
    expect(openChannelAt(context, ref), (serverId: 'conf:abc', channelId: 'chat'));
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 6));
  });

  testWidgets('a direct message on the left offers no Mention', (tester) async {
    await pumpShell(tester, left: null);
    openUserMenu(
        tester.element(find
            .descendant(
                of: find.byType(ChatPane), matching: find.byType(EditableText))
            .last),
        _b);
    await beat(tester);
    expect(find.text('Profile'), findsOneWidget);
    expect(find.text('Mention'), findsNothing);
    await tester.tapAt(const Offset(5, 5));
    await leave(tester);
  });

  Finder pane(int index) =>
      find.byWidgetPredicate((w) => switch (w) {
            ChannelChatPane(:final splitPaneIndex) => splitPaneIndex == index,
            ChatPane(:final splitPaneIndex) => splitPaneIndex == index,
            _ => false,
          });

  Finder typed(String name) =>
      find.byWidgetPredicate((w) => w.runtimeType.toString() == name);

  // Where each part stands comes from this sum and nothing else: the list's fixed
  // width leaves first, and the divider shares out what remains.
  for (final width in [800.0, 1000.0, 1440.0, 2500.0]) {
    for (final (what, list, open) in <(String, double, void Function(SplitViewNotifier))>[
      ('a channel', 200, (s) => s.navigateRightToServer(_b, channelId: 'b1')),
      ('a direct message', 0, (s) => s.navigateRightToPeer('p_nova')),
    ]) {
      testWidgets('at $width px with $what on the right the panes stand where the '
          'divider puts them', (tester) async {
        // A narrow header does not fit in the test font, which is wider than ours.
        final report = FlutterError.onError!;
        FlutterError.onError = (d) =>
            '${d.exception}'.contains('overflowed') ? null : report(d);
        addTearDown(() => FlutterError.onError = report);
        final c = await pumpShell(tester, split: false, size: Size(width, 900));
        final split = c.read(splitViewProvider.notifier)..openSplit();
        open(split);
        for (final at in [0.3, 0.3337, 0.5, 0.6181, 0.7]) {
          split.setDividerPosition(at);
          await beat(tester);
          final area = tester.getRect(typed('_DockChatArea'));
          final l = (at * 1000).round(), r = ((1 - at) * 1000).round();
          final left = (area.width - 6 - list) * l / (l + r);
          final right = area.left + left + 6 + list;
          void stands(Finder part, double x, double w) {
            final rect = tester.getRect(part);
            expect(rect.left, moreOrLessEquals(x, epsilon: 0.001), reason: '$at');
            expect(rect.width, moreOrLessEquals(w, epsilon: 0.001), reason: '$at');
            expect(rect.bottom, area.bottom, reason: '$at');
          }

          stands(pane(0), area.left, left);
          stands(typed('_SplitDivider'), area.left + left, 6);
          if (list > 0) stands(typed('_RightPaneSidebar'), right - list, list);
          stands(pane(1), right, area.right - right);
        }
        FlutterError.onError = report;
        await leave(tester);
      });
    }
  }

  testWidgets('picking a channel on the right leaves the left pane as it is: its '
      'place, its unsent files, its own server', (tester) async {
    final c = await pumpShell(tester);
    const file = StagedAttachment(path: '/x/a.png', name: 'a.png', sizeBytes: 9);
    Finder staged(int index) => find.descendant(
        of: pane(index), matching: find.byType(StagedAttachmentStrip));
    for (final i in [0, 1]) {
      tester
          .widget<ChatDropZone>(find.descendant(
              of: pane(i), matching: find.byType(ChatDropZone)))
          .onFilesDropped(const [file]);
    }
    await beat(tester);
    expect(staged(0), findsOneWidget);
    expect(staged(1), findsOneWidget);
    final before = tester.state(pane(0));

    await tester.tap(right('plays'));
    await beat(tester);
    expect(c.read(splitViewProvider).rightPane!.channelId, 'b2');
    expect(tester.state(pane(0)), same(before));
    expect(staged(0), findsOneWidget);
    // The right pane is another channel's now, so its files went with the old one,
    // as they do in a window that is not split.
    expect(staged(1), findsNothing);

    final leftScope = ProviderScope.containerOf(tester.element(pane(0)));
    expect(leftScope.read(selectedServerProvider), _a);
    expect(leftScope.read(selectedChannelProvider), 'a1');
    final rightScope = ProviderScope.containerOf(tester.element(pane(1)));
    expect(rightScope.read(selectedServerProvider), _b);
    expect(rightScope.read(selectedChannelProvider), 'b2');
    await leave(tester);
  });

  testWidgets('a vaulted video in either pane asks the server of that pane',
      (tester) async {
    // Its own timer would outlive the test.
    VisibilityDetectorController.instance.updateInterval = Duration.zero;
    await pumpShell(tester,
        extra: [channelChatProvider.overrideWith(_Videos.new)]);
    for (final i in [0, 1]) {
      await tester.tap(find.descendant(
          of: pane(i), matching: find.byIcon(LucideIcons.play)));
      await beat(tester);
    }
    expect(store.vault, [(_a, 'cid-a1'), (_b, 'cid-b1')]);
    await leave(tester);
  });

  Finder box(int index) =>
      find.descendant(of: pane(index), matching: find.byType(EditableText)).last;

  testWidgets('Message from the right chat opens on the right, whichever pane '
      'has focus', (tester) async {
    final c = await pumpShell(tester);
    for (final focus in [0, 1]) {
      c.read(splitViewProvider.notifier)
        ..navigateRightToServer(_b, channelId: 'b1')
        ..setFocus(focus);
      await beat(tester);
      openUserMenu(tester.element(box(1)), _b);
      await beat(tester);
      await tester.tap(find.text('Message'));
      await beat(tester);
      expect(c.read(splitViewProvider).rightPane!.peerId, 'p_nova');
      expect(tester.widget<ChatPane>(pane(1)).peerId, 'p_nova');
      // The left pane keeps its channel and its list.
      expect(c.read(selectedServerProvider), _a);
      expect(c.read(channelListProvider), isNotEmpty);
      expect(tester.widget<ChannelChatPane>(pane(0)).serverId, _a);
    }
    await leave(tester);
  });

  testWidgets('the right message box types and posts into the right channel',
      (tester) async {
    await pumpShell(tester);
    await tester.enterText(box(1), 'hello there');
    await beat(tester);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await beat(tester, 20);
    expect(store.typing, [(_b, 'b1')]);
    expect(store.sent, [(_b, 'b1', 'hello there')]);
    expect(tester.widget<EditableText>(box(1)).controller.text, isEmpty);
    await leave(tester);
  });

  testWidgets("the right message box keeps the right channel's own rules",
      (tester) async {
    store.mediaOnly.add('b1');
    store.readOnly.add('b2');
    final c = await pumpShell(tester);
    await tester.enterText(box(1), 'words');
    await beat(tester);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await beat(tester);
    expect(find.textContaining('media-only channel'), findsOneWidget);
    expect(store.sent, isEmpty);
    await tester.enterText(box(0), 'words');
    await beat(tester);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await beat(tester, 20);
    expect(store.sent, [(_a, 'a1', 'words')]);
    c.read(splitViewProvider.notifier).setRightChannel('b2');
    await beat(tester);
    expect(
        find.descendant(
            of: pane(1), matching: find.textContaining("don't have permission")),
        findsOneWidget);
    expect(box(0), findsOneWidget);
    await leave(tester);
  });

  testWidgets("another manager's edit within 1.5 s of ours on the right shows, "
      'and our next edit keeps it', (tester) async {
    final c = await pumpShell(tester);
    await rename(tester, right('Reading'), 'Shelf');
    // Their edit lands: the node says so once.
    store.layouts[_b] = ['Shelf', #b1, #b2, 'Cellar', #b3, 'Theirs'];
    (c.read(serverListProvider.notifier) as _Servers).touch(_b);
    await tester.pump(const Duration(seconds: 2));
    await beat(tester);
    expect(right('Theirs'), findsOneWidget);
    await rename(tester, right('Cellar'), 'Vault');
    expect(store.writes.last, '$_b: Shelf b1 b2 Vault b3 Theirs');
    await leave(tester);
  });

  testWidgets('a category edit hits the category it names, also when the list '
      'moved under its dialog', (tester) async {
    final c = await pumpShell(tester);
    void theirs(List<Object> layout) {
      store.layouts[_b] = layout;
      (c.read(serverListProvider.notifier) as _Servers).touch(_b);
    }

    await menu(tester, right('Cellar'), 'Delete category');
    theirs(['Reading', #b1, #b2, 'Stage', 'Cellar', #b3]);
    await beat(tester);
    await tester.tap(find.text('Delete').last);
    await beat(tester);
    expect(store.writes, ['$_b: Reading b1 b2 Stage b3']);
    await tester.pump(const Duration(seconds: 2));

    await menu(tester, right('Reading'), 'Rename category');
    theirs(['Stage', #b1, #b2, #b3]);
    await beat(tester);
    await tester.enterText(find.byType(EditableText).last, 'Shelf');
    await tester.tap(find.text('Rename').last);
    await beat(tester);
    expect(find.text(kChannelListGone), findsOneWidget);
    expect(store.writes, hasLength(1));
    await tester.tap(find.text('Cancel'));
    await leave(tester);
  });

  for (final (row, category, button) in [
    ('Rename category', 'Reading', 'Rename'),
    ('Delete category', 'Cellar', 'Delete'),
  ]) {
    testWidgets('a split that closes under "$row" says why nothing changes',
        (tester) async {
      final c = await pumpShell(tester);
      await menu(tester, right(category), row);
      if (button == 'Rename') {
        await tester.enterText(find.byType(EditableText).last, 'Shelf');
      }
      c.read(splitViewProvider.notifier).closeSplit();
      await beat(tester);
      await tester.tap(find.text(button).last);
      await beat(tester);
      expect(tester.takeException(), isNull);
      expect(find.text(kChannelListGone), findsOneWidget);
      expect(store.writes, isEmpty);
      await tester.tap(find.text('Cancel'));
      await leave(tester);
    });
  }

  const file = StagedAttachment(path: '/x/a.png', name: 'a.png', sizeBytes: 9);
  Finder conversation() =>
      find.byWidgetPredicate((w) => w is ChannelChatPane || w is ChatPane);

  /// Stages a file and types in the left (or only) conversation.
  Future<State> startSomething(WidgetTester t) async {
    final chat = conversation().first;
    t
        .widget<ChatDropZone>(
            find.descendant(of: chat, matching: find.byType(ChatDropZone)))
        .onFilesDropped(const [file]);
    await beat(t);
    expect(find.descendant(of: chat, matching: find.byType(StagedAttachmentStrip)),
        findsOneWidget);
    return t.state(chat);
  }

  for (final where in ['one window', 'the left pane', 'Classic']) {
    testWidgets('$where starts over when the next server holds a channel with '
        'the same id', (tester) async {
      store.names[_b] = {'a1': 'general'};
      store.layouts[_b] = [#a1];
      final c = await pumpShell(tester, split: where == 'the left pane');
      if (where == 'Classic') {
        c.read(layoutModeProvider.notifier).state = LayoutMode.classic;
        await beat(tester);
      }
      final before = await startSomething(tester);
      await c.read(channelListProvider.notifier).loadForServer(_b);
      await c.read(channelLayoutProvider.notifier).loadForServer(_b);
      c.read(selectedServerProvider.notifier).state = _b;
      await beat(tester);
      expect(tester.widget<ChannelChatPane>(conversation().first).serverId, _b);
      expect(tester.state(conversation().first), isNot(same(before)));
      expect(
          find.descendant(
              of: conversation().first,
              matching: find.byType(StagedAttachmentStrip)),
          findsNothing);
      await leave(tester);
    });
  }

  for (final (what, left) in [('a channel', _a), ('a direct message', null)]) {
    testWidgets('$what on the left stays as it is while the split opens and closes',
        (tester) async {
      final c = await pumpShell(tester, left: left, split: false);
      final split = c.read(splitViewProvider.notifier);
      final before = await startSomething(tester);
      void same_(int? index) {
        final chat = conversation().first;
        expect(tester.state(chat), same(before));
        expect(
            find.descendant(
                of: chat, matching: find.byType(StagedAttachmentStrip)),
            findsOneWidget);
        expect(
            switch (tester.widget(chat)) {
              ChannelChatPane(:final splitPaneIndex) => splitPaneIndex,
              ChatPane(:final splitPaneIndex) => splitPaneIndex,
              _ => -1,
            },
            index);
      }

      split.openSplit();
      await beat(tester);
      same_(0);
      split.navigateRightToServer(_b, channelId: 'b1');
      await beat(tester);
      same_(0);
      split.closePane(1);
      await beat(tester);
      same_(null);
      expect(conversation(), findsOneWidget);
      split.openSplit();
      await beat(tester);
      same_(0);
      split.closeSplit();
      await beat(tester);
      same_(null);
      await leave(tester);
    });
  }

  testWidgets('one window gives the chat its whole place, and the split none of it '
      'back late', (tester) async {
    final c = await pumpShell(tester, split: false);
    final area = tester.getRect(typed('_DockChatArea'));
    expect(tester.getRect(conversation()), area);
    c.read(splitViewProvider.notifier).openSplit();
    // Two frames: nothing slides into place.
    await tester.pump();
    await tester.pump();
    final opened = tester.getRect(pane(0));
    await beat(tester);
    expect(tester.getRect(pane(0)), opened);
    c.read(splitViewProvider.notifier).closeSplit();
    await tester.pump();
    await tester.pump();
    expect(tester.getRect(conversation()), area);
    await leave(tester);
  });

  testWidgets('closing the left pane brings the right conversation over',
      (tester) async {
    final c = await pumpShell(tester);
    c.read(splitViewProvider.notifier).closePane(0);
    await beat(tester);
    expect(c.read(selectedServerProvider), _b);
    expect(tester.widget<ChannelChatPane>(conversation()).channelId, 'b1');
    expect(tester.widget<ChannelChatPane>(conversation()).splitPaneIndex, isNull);
    await leave(tester);
  });

  testWidgets('a right pane whose server cannot be read is let go, not tried '
      'again later', (tester) async {
    final c = await pumpShell(tester);
    final left = c.read(selectedServerProvider);
    store.unreadableChannels.add(_b);
    c.read(splitViewProvider.notifier).closePane(0);
    await beat(tester);
    expect(tester.takeException(), isNull);
    expect(c.read(splitViewProvider).pendingMigration, isNull);
    store.unreadableChannels.clear();
    c.read(splitViewProvider.notifier).setDividerPosition(0.6);
    await beat(tester);
    expect(c.read(selectedServerProvider), left);
    await leave(tester);
  });

  testWidgets('opening a split takes the keyboard from the left message box',
      (tester) async {
    final c = await pumpShell(tester, split: false);
    final box = find
        .descendant(of: conversation(), matching: find.byType(EditableText))
        .last;
    await tester.tap(box);
    await beat(tester);
    final keyboard = tester.widget<EditableText>(box).focusNode;
    expect(keyboard.hasFocus, isTrue);
    c.read(splitViewProvider.notifier).openSplit();
    await beat(tester);
    expect(c.read(splitViewProvider).focusedPane, 1);
    expect(keyboard.hasFocus, isFalse);
    await leave(tester);
  });

  testWidgets('Home on the left makes room for the split and comes back',
      (tester) async {
    final c = await pumpShell(tester, left: null, split: false);
    c.read(selectedPeerProvider.notifier).state = null;
    await beat(tester);
    expect(find.byType(HomeDashboard), findsOneWidget);
    c.read(splitViewProvider.notifier).openSplit();
    await beat(tester);
    expect(find.byType(HomeDashboard), findsNothing);
    expect(find.text('Select a conversation'), findsNWidgets(2));
    c.read(splitViewProvider.notifier).closeSplit();
    await beat(tester);
    expect(find.byType(HomeDashboard), findsOneWidget);
    expect(tester.takeException(), isNull);
    await leave(tester);
  });

  testWidgets('a voice room on the left gives way to its chat and comes back',
      (tester) async {
    store.voice.add('a1');
    final c = await pumpShell(tester, split: false);
    expect(typed('VoiceChannelPane'), findsOneWidget);
    c.read(splitViewProvider.notifier).openSplit();
    await beat(tester);
    expect(typed('VoiceChannelPane'), findsNothing);
    expect(pane(0), findsOneWidget);
    c.read(splitViewProvider.notifier).closeSplit();
    await beat(tester);
    expect(typed('VoiceChannelPane'), findsOneWidget);
    expect(tester.takeException(), isNull);
    await leave(tester);
  });

  const friend = kFriendPeerId1;

  WidgetRef refAt(Element row) {
    WidgetRef? ref;
    row.visitAncestorElements((e) {
      if (e is WidgetRef) ref = e as WidgetRef;
      return ref == null;
    });
    return ref!;
  }

  void openCard(Element row) => showProfileCardPopup(
      context: row,
      ref: refAt(row),
      peerId: friend,
      anchorOf: () => const Offset(600, 300));

  for (final (how, open) in <(String, Future<void> Function(WidgetTester, Element, ProviderContainer))>[
    ('the card', (t, row, c) async => openCard(row)),
    ('the card opened wide', (t, row, c) async {
      openCard(row);
      await beat(t);
      await t.tap(find.byIcon(LucideIcons.maximize2));
      await beat(t);
      expect(find.byType(ProfileDialog), findsOneWidget);
    }),
    ('the full profile', (t, row, c) async {
      c.read(profileCardStyleProvider.notifier).state = ProfileCardStyle.expanded;
      openCard(row);
      await beat(t);
      expect(find.byType(ProfileDialog), findsOneWidget);
    }),
    ("the menu's profile", (t, row, c) async {
      showUserContextMenu(
          context: row,
          ref: refAt(row),
          peerId: friend,
          anchor: const Offset(600, 300));
      await beat(t);
      await t.tap(find.text('Profile'));
    }),
    ('the menu', (t, row, c) async => showUserContextMenu(
        context: row,
        ref: refAt(row),
        peerId: friend,
        anchor: const Offset(600, 300))),
  ]) {
    testWidgets('Message in $how opens in the pane it was opened from, which gets '
        'the focus', (tester) async {
      final c = await pumpShell(tester);
      final split = c.read(splitViewProvider.notifier);

      split.setFocus(0);
      await beat(tester);
      await open(tester, tester.element(box(1)), c);
      await beat(tester);
      await tester.tap(find.text('Message'));
      await beat(tester);
      expect(c.read(splitViewProvider).rightPane!.peerId, friend);
      expect(c.read(splitViewProvider).focusedPane, 1);
      expect(tester.widget<ChatPane>(pane(1)).peerId, friend);
      expect(c.read(selectedServerProvider), _a);
      expect(c.read(selectedPeerProvider), isNull);

      split.navigateRightToServer(_b, channelId: 'b1');
      split.setFocus(1);
      await beat(tester);
      await open(tester, tester.element(box(0)), c);
      await beat(tester);
      await tester.tap(find.text('Message'));
      await beat(tester);
      expect(c.read(selectedPeerProvider), friend);
      expect(c.read(splitViewProvider).focusedPane, 0);
      expect(c.read(splitViewProvider).rightPane!.channelId, 'b1');
      expect(tester.widget<ChatPane>(pane(0)).peerId, friend);
      expect(find.byType(ProfileDialog), findsNothing);
      await leave(tester);
    });
  }

  testWidgets('Message on a card whose split closed opens in the one window',
      (tester) async {
    final c = await pumpShell(tester);
    openCard(tester.element(box(1)));
    await beat(tester);
    c.read(splitViewProvider.notifier).closeSplit();
    await beat(tester);
    await tester.tap(find.text('Message'));
    await beat(tester);
    expect(c.read(selectedPeerProvider), friend);
    expect(c.read(splitViewProvider).isSplit, isFalse);
    expect(tester.takeException(), isNull);
    await leave(tester);
  });

  // Who is open left and right (null = a channel), from which pane the friend is
  // removed, and what stays: the left person, and the right one if the split does.
  for (final (left, right_, from, leftAfter, rightAfter) in [
    (friend, friend, 0, null, null),
    (friend, friend, 1, null, null),
    (friend, 'p_nova', 0, null, 'p_nova'),
    (friend, 'p_nova', 1, null, 'p_nova'),
    ('p_nova', friend, 0, 'p_nova', null),
    ('p_nova', friend, 1, 'p_nova', null),
  ]) {
    testWidgets('removing a friend from pane $from with ${left == friend ? 'them' : 'another'} '
        'left and ${right_ == friend ? 'them' : 'another'} right lets go of them in '
        'both', (tester) async {
      final friends = _Friends();
      final c = await pumpShell(tester,
          left: null, extra: [friendsProvider.overrideWith(() => friends)]);
      c.read(selectedPeerProvider.notifier).state = left;
      c.read(splitViewProvider.notifier).navigateRightToPeer(right_);
      await beat(tester);
      final done = removeFriendAndTidy(refAt(tester.element(box(from))), friend);
      await beat(tester);
      expect(c.read(selectedPeerProvider), left, reason: 'not removed yet');
      expect(c.read(splitViewProvider).rightPane?.peerId, right_);
      friends.answer.complete();
      await done;
      await beat(tester);
      expect(c.read(selectedPeerProvider), leftAfter);
      expect(c.read(splitViewProvider).rightPane?.peerId, rightAfter);
      expect(c.read(splitViewProvider).isSplit, rightAfter != null);
      expect(find.byWidgetPredicate((w) => w is ChatPane && w.peerId == friend),
          findsNothing);
      expect(tester.takeException(), isNull);
      await leave(tester);
    });
  }

  testWidgets('a pane that closed during the removal is not an error, and a chat '
      'opened meanwhile stays', (tester) async {
    final friends = _Friends();
    final c = await pumpShell(tester,
        left: null, extra: [friendsProvider.overrideWith(() => friends)]);
    c.read(selectedPeerProvider.notifier).state = friend;
    c.read(splitViewProvider.notifier).navigateRightToPeer(friend);
    await beat(tester);
    final done = removeFriendAndTidy(refAt(tester.element(box(1))), friend);
    c.read(splitViewProvider.notifier).closeSplit();
    c.read(selectedPeerProvider.notifier).state = 'p_nova';
    await beat(tester);
    friends.answer.complete();
    await done;
    await beat(tester);
    expect(c.read(selectedPeerProvider), 'p_nova');
    expect(tester.takeException(), isNull);
    await leave(tester);
  });
}
