// The computer's shell around channels marked NSFW: the sidebar, what is open, what a
// click on a server opens, and the same in a split's right pane, which shows another
// server (#137, paths 4, 7, 8, 9, 12, 13, 14, 23).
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
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/models/strip_item.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/hidden_channels_provider.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/ui/media/media_item.dart';
import 'package:hollow/src/ui/media/media_viewer_route.dart';
import 'package:hollow/src/core/providers/layout_provider.dart';
import 'package:hollow/src/core/providers/server_banner_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart';
import 'package:hollow/src/core/providers/split_view_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/rust/api/age_gate.dart' show AgeGateFfi;
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/identity.dart';
import 'package:hollow/src/rust/api/recovery.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/components/server_name_text.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';
import 'package:hollow/src/ui/shell/hollow_shell.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

final marked = <String>{};
final rooms = <String>{};
var shows = false;
final writes = <(String, List<String>)>[];
final visibilityWrites = <String>[];

/// Layouts written here, over the ones the servers came with.
final stored = <String, String>{};

/// Channels the person lost access to, and ones made here, per server.
final noAccess = <String>{};
final unreadable = <String>{};
final made = <String, String>{};
final logged = <String>[];

crdt_api.ChannelFfi _ch(String id, String name) => crdt_api.ChannelFfi(
    channelId: id, name: name, channelType: rooms.contains(id) ? 'voice' : 'text', visibility: 'everyone', posting: 'everyone',
    slowMode: 0, mediaOnly: false, visibilityLabels: const [], postingLabels: const [],
    meCanSee: !noAccess.contains(id) && (shows || !marked.contains(id)), meCanPost: shows || !marked.contains(id), chatOpen: true, voiceChat: 'server',
    nsfw: marked.contains(id), nsfwHidden: !noAccess.contains(id) && !shows && marked.contains(id));

String layoutOf(String server) => server == kServerId1
    ? '[{"type":"category","name":"Town"},{"type":"channel","channel_id":"a1"},{"type":"category","name":"Late"},{"type":"channel","channel_id":"a2"},{"type":"category","name":"Day"},{"type":"channel","channel_id":"a3"}]'
    : '[{"type":"category","name":"Reading"},{"type":"channel","channel_id":"b1"},{"type":"channel","channel_id":"b2"},{"type":"category","name":"Cellar"},{"type":"channel","channel_id":"b3"}]';

class _Api implements RustLibApi {
  @override
  Future<bool> crateApiStorageHasIdentity() async => true;
  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async => null;
  @override
  Future<void> crateApiStorageMarkLinkThrowaway() async {}
  @override
  Future<IdentityInfo> crateApiIdentityUnlockIdentity({String? password}) =>
      Future.value(const IdentityInfo(peerId: 'me', devicePeerId: 'me-device'));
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
  Future<List<crdt_api.ChannelFfi>> crateApiCrdtGetServerChannels({required String serverId}) async =>
      unreadable.contains(serverId) ? throw 'Message store is not open' : [
        ...serverId == kServerId1
            ? [_ch('a1', 'general'), _ch('a2', 'after-dark'), _ch('a3', 'photos')]
            : [_ch('b1', 'books'), _ch('b2', 'plays'), _ch('b3', 'wine')],
        if (made[serverId] case final name?) _ch('new', name),
      ];
  @override
  Future<String> crateApiCrdtCreateChannel(
      {required String serverId, required String name, String? category, required String channelType}) async {
    made[serverId] = name;
    return 'new';
  }
  @override
  Future<void> crateApiCrdtSetChannelVisibility(
          {required String serverId, required String channelId, required String visibility}) async =>
      visibilityWrites.add('$serverId $channelId $visibility');
  @override
  Future<String> crateApiCrdtGetChannelLayout({required String serverId}) async =>
      stored[serverId] ?? layoutOf(serverId);
  @override
  Future<void> crateApiCrdtUpdateChannelLayout({required String serverId, required String layoutJson}) async {
    stored[serverId] = layoutJson;
    writes.add((serverId, [for (final i in jsonDecode(layoutJson) as List) (i as Map)['channel_id'] as String? ?? i['name'] as String]));
  }
  @override
  Future<List<String>> crateApiAgeGateNsfwHiddenChannels({String? serverId}) async =>
      [if (!shows) for (final c in marked) '${c.startsWith('a') ? kServerId1 : kServerId2}:$c'];
  @override
  Future<AgeGateFfi> crateApiAgeGateAgeGateStatus() async => AgeGateFfi(
      platform: 'desktop', phonesAllow: false, localAllow: false, allowedHere: true, asked: true, showNsfwChannels: shows);
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async =>
      logged.add(message);
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

final class _NoProfiles extends IOOverrides {
  @override
  File createFile(String path) =>
      path.endsWith('profiles.json') || path.endsWith('identity.key') || path.endsWith('custom_background.img')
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

/// Sitting in the other server's voice room.
class _InWine extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
      currentServerId: kServerId2, currentChannelId: 'b3', currentChannelName: 'wine');
}

class _Strip extends ServerStripLayoutNotifier {
  @override
  List<StripItem> build() =>
      const [ServerStripItem(serverId: kServerId2), ServerStripItem(serverId: kServerId1)];
}

class _Banners extends ServerBannerNotifier {
  @override
  Map<String, ServerBannerEntry> build() => const {};
  @override
  Future<void> loadBanner(String serverId) async {}
}

var _mode = LayoutMode.dock;

class _Layout extends LayoutModeNotifier {
  @override
  LayoutMode build() => _mode;
  @override
  Future<void> load() async {}
}

Future<void> beat(WidgetTester t, [int n = 12]) async {
  for (var i = 0; i < n; i++) {
    await t.pump(const Duration(milliseconds: 50));
  }
}

Future<ProviderContainer> pumpShell(WidgetTester tester,
    {List<Override> extra = const []}) async {
  writes.clear();
  logged.clear();
  IOOverrides.global = _NoProfiles();
  addTearDown(() => IOOverrides.global = null);
  const size = Size(2500, 900);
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
      layoutModeProvider.overrideWith(_Layout.new),
      shopAvailableProvider.overrideWithValue(true),
      overallConnectionProvider.overrideWithValue(OverallConnection.connected),
      connectionStatusProvider.overrideWith(TestRelayStatus.new),
      myPermissionsProvider.overrideWith((ref, serverId) async => Permission.all),
      myRoleProvider.overrideWith((ref, serverId) async => 'owner'),
      selectedServerProvider.overrideWith((_) => kServerId1),
      selectedChannelProvider.overrideWith((_) => 'a1'),
      serverLabelsProvider.overrideWith((ref, serverId) async => const []),
      ...extra,
    ]),
    child: MaterialApp(navigatorKey: hollowNavigatorKey, debugShowCheckedModeBanner: false, theme: HollowThemeData.dark(), home: const HollowShell()),
  ));
  await beat(tester);
  final c = ProviderScope.containerOf(tester.element(find.byType(HollowShell)));
  c.listen(hiddenChannelsEffectsProvider, (_, _) {});
  await c.read(ageGateProvider.notifier).load();
  await c.read(channelListProvider.notifier).loadForServer(kServerId1);
  await c.read(channelLayoutProvider.notifier).loadForServer(kServerId1);
  await beat(tester);
  return c;
}

/// The shell with the other server's [channel] open on the right.
Future<ProviderContainer> pumpSplit(WidgetTester tester,
    {String channel = 'b1', List<Override> extra = const []}) async {
  final c = await pumpShell(tester, extra: extra);
  c.read(splitViewProvider.notifier).openSplit();
  c.read(splitViewProvider.notifier).navigateRightToServer(kServerId2, channelId: channel);
  await beat(tester);
  return c;
}

/// A change to a server's channels as this device hears of it.
Future<void> changed(WidgetTester tester, ProviderContainer c, String server) async {
  await c.read(ageGateProvider.notifier).loadChannels(server);
  (c.read(serverListProvider.notifier) as _Servers).touch(server);
  await beat(tester);
}

/// The channel the right pane draws, null when it draws no chat.
String? rightChat(WidgetTester tester) => tester
    .widgetList<ChannelChatPane>(find.byType(ChannelChatPane))
    .where((p) => p.splitPaneIndex == 1)
    .firstOrNull
    ?.channelId;

String? rightOpen(ProviderContainer c) => c.read(splitViewProvider).rightPane?.channelId;

Future<void> leave(WidgetTester tester, ProviderContainer c) async {
  c.read(layoutModeProvider.notifier).state = LayoutMode.classic;
  await tester.pump();
  await tester.pump(const Duration(seconds: 6));
}

Future<void> rightClick(WidgetTester t, Finder f) async {
  final g = await t.startGesture(t.getCenter(f), kind: PointerDeviceKind.mouse, buttons: kSecondaryMouseButton);
  await g.up();
  await beat(t);
}

Finder inPane(int i, String text) => find.descendant(of: find.byType(ChannelSidebar).at(i), matching: find.text(text));

void main() {
  setUpAll(() async {
    RustLib.initMock(api: _Api());
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });
  setUp(() {
    marked.clear();
    noAccess.clear();
    unreadable.clear();
    stored.clear();
    made.clear();
    visibilityWrites.clear();
    rooms.clear();
    shows = false;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('plugins.flutter.io/path_provider'), (_) async => null);
  });

  testWidgets('path 4: the desktop list: line, category gone, badge when shown, and the menu renames the category pressed', (tester) async {
    marked.add('a2');
    final c = await pumpShell(tester);
    expect(find.text('after-dark'), findsNothing);
    expect(find.text('Late'), findsNothing);
    expect(find.text('1 NSFW channel hidden'), findsOneWidget);
    expect(find.byType(NsfwBadge), findsNothing);
    await rightClick(tester, find.text('Day'));
    await tester.tap(find.text('Rename category'));
    await beat(tester);
    await tester.enterText(find.byType(EditableText).last, 'Noon');
    await tester.tap(find.text('Rename').last);
    await beat(tester);
    expect(writes.single.$1, kServerId1);
    expect(writes.single.$2, ['Town', 'a1', 'Late', 'a2', 'Noon', 'a3']);
    shows = true;
    await c.read(ageGateProvider.notifier).load();
    await beat(tester);
    expect(find.text('after-dark'), findsOneWidget);
    expect(find.byType(NsfwBadge), findsOneWidget);
    expect(find.text('1 NSFW channel hidden'), findsNothing);
    // A voice room's row carries it too.
    rooms.add('a3');
    marked.add('a3');
    await c.read(channelListProvider.notifier).loadForServer(kServerId1);
    await beat(tester);
    expect(find.byType(NsfwBadge), findsNWidgets(2));
    await tester.pump(const Duration(seconds: 3));
    await leave(tester, c);
  });

  testWidgets('path 23: marking a channel while it is open leaves it, and says why once', (tester) async {
    final c = await pumpShell(tester);
    c.read(selectedChannelProvider.notifier).state = 'a2';
    await beat(tester);
    marked.add('a2');
    await c.read(ageGateProvider.notifier).loadChannels(kServerId1);
    await beat(tester);
    expect(c.read(selectedChannelProvider), 'a1');
    expect(find.text('#after-dark was marked NSFW and is hidden now.'), findsOneWidget);
    expect(logged.where((l) => l.contains('channel_hidden')), hasLength(1));
    await leave(tester, c);
  });

  testWidgets('path 70: a picture of the channel open full screen goes with the channel', (tester) async {
    final c = await pumpShell(tester);
    c.read(selectedChannelProvider.notifier).state = 'a2';
    await beat(tester);
    unawaited(Navigator.of(tester.element(find.byType(ChannelSidebar).first)).push(mediaViewerRoute(
        item: const MediaItem(
            attachment: FileAttachment(fileId: 'f', fileName: 'adult.webp', fileExt: 'webp', mimeType: 'image/webp', sizeBytes: 1, isImage: true, totalChunks: 1)),
        mediaContext: const MediaContext(contextType: 'channel', contextId: '$kServerId1:a2'))));
    await beat(tester);
    expect(find.byType(MediaViewerView), findsOneWidget, reason: 'control');
    marked.add('a2');
    await c.read(ageGateProvider.notifier).loadChannels(kServerId1);
    await beat(tester);
    expect(c.read(selectedChannelProvider), 'a1', reason: 'the pane under it left');
    final n = find.byType(MediaViewerView).evaluate().length;
    if (n > 0) Navigator.of(tester.element(find.byType(MediaViewerView))).pop();
    await beat(tester);
    await leave(tester, c);
    expect(n, 0);
  });

  testWidgets('path 7: the right list leaves marked channels and their category out, '
      'says how many, and keeps its categories as another channel opens', (tester) async {
    marked.addAll(['a2', 'b3']);
    final c = await pumpSplit(tester);
    void hidden() {
      expect(inPane(1, 'wine'), findsNothing);
      expect(inPane(1, 'Cellar'), findsNothing);
      expect(inPane(1, 'Reading'), findsOneWidget);
      expect(inPane(1, '1 NSFW channel hidden'), findsOneWidget);
    }

    hidden();
    await tester.tap(inPane(1, 'plays'));
    await beat(tester);
    expect((rightOpen(c), rightChat(tester)), ('b2', 'b2'));
    hidden();
    shows = true;
    await c.read(ageGateProvider.notifier).load();
    await beat(tester);
    expect(inPane(1, 'Cellar'), findsOneWidget);
    expect(inPane(1, '1 NSFW channel hidden'), findsNothing);
    final badge = find.byType(NsfwBadge);
    expect(find.descendant(of: find.byType(ChannelSidebar).at(1), matching: badge), findsOneWidget);
    // The header of the chat names the mark too, on this server's own word.
    final rightHeader = find.descendant(of: find.byType(ChannelChatPane).at(1), matching: badge);
    expect(rightHeader, findsNothing);
    await tester.tap(inPane(1, 'wine'));
    await beat(tester);
    expect(rightHeader, findsOneWidget);
    expect(find.descendant(of: find.byType(ChannelChatPane).at(0), matching: badge), findsNothing);
    await leave(tester, c);
  });

  testWidgets('path 7: the line under the right list opens the setting', (tester) async {
    marked.add('b3');
    final c = await pumpSplit(tester);
    await tester.tap(inPane(1, '1 NSFW channel hidden'));
    await beat(tester);
    expect(c.read(openShellTabProvider), ShellTab.settings);
    setShellTab(c.read, null);
    await leave(tester, c);
  });

  testWidgets('path 8 and 9: a channel marked while open on the right leaves the pane, '
      'which says why once', (tester) async {
    final c = await pumpSplit(tester);
    expect((rightOpen(c), rightChat(tester)), ('b1', 'b1'), reason: 'control');
    marked.add('b1');
    // The hidden set hears of a mark before the list does.
    await c.read(ageGateProvider.notifier).loadChannels(kServerId2);
    await tester.pump();
    expect(rightChat(tester), isNot('b1'));
    await changed(tester, c, kServerId2);
    expect((rightOpen(c), rightChat(tester)), ('b2', 'b2'));
    expect(c.read(selectedChannelProvider), 'a1', reason: 'the left pane stays');
    expect(find.text('#books was marked NSFW and is hidden now.'), findsOneWidget);
    expect(logged.where((l) => l.contains('channel_hidden')), hasLength(1));
    expect(inPane(1, 'books'), findsNothing);
    // With the last ones marked too, the pane shows none.
    marked.addAll(['b2', 'b3']);
    await changed(tester, c, kServerId2);
    expect((rightOpen(c), rightChat(tester)), (null, null));
    await leave(tester, c);
  });

  testWidgets('path 8 and 9: the right pane leaves without a word when the person turns '
      'the switch off, or lost access', (tester) async {
    marked.add('b1');
    shows = true;
    final c = await pumpSplit(tester);
    expect(rightChat(tester), 'b1', reason: 'control');
    shows = false;
    await c.read(ageGateProvider.notifier).load();
    await beat(tester);
    expect((rightOpen(c), rightChat(tester)), ('b2', 'b2'));
    // A lapsed grant: nothing comes from the server.
    noAccess.add('b2');
    c.invalidate(serverChannelsProvider(kServerId2));
    await beat(tester);
    expect((rightOpen(c), rightChat(tester)), ('b3', 'b3'));
    expect(logged.where((l) => l.contains('channel_hidden')), isEmpty);
    await leave(tester, c);
  });

  testWidgets('path 8 and 9: a right list that cannot be read moves the pane nowhere',
      (tester) async {
    unreadable.add(kServerId2);
    final c = await pumpSplit(tester);
    shows = true;
    await c.read(ageGateProvider.notifier).load();
    await beat(tester);
    expect(rightOpen(c), 'b1');
    await leave(tester, c);
  });

  testWidgets('path 8 and 9: the room we sit in stays open on the right when it is marked',
      (tester) async {
    rooms.add('b3');
    final c = await pumpSplit(tester, channel: 'b3',
        extra: [voiceChannelProvider.overrideWith(_InWine.new)]);
    marked.add('b3');
    await changed(tester, c, kServerId2);
    expect((rightOpen(c), rightChat(tester)), ('b3', 'b3'));
    expect(inPane(1, 'wine'), findsOneWidget);
    await leave(tester, c);
  });

  testWidgets('path 14: the dock opens a server on the right on a channel it lists',
      (tester) async {
    final c = await pumpShell(tester);
    marked.add('b3');
    await c.read(ageGateProvider.notifier).load();
    c.read(lastChannelPerServerProvider.notifier).state = {kServerId2: 'b3'};
    c.read(splitViewProvider.notifier).openSplit();
    await beat(tester);
    final opened = <String?>[];
    c.listen(splitViewProvider, (_, s) => opened.add(s.rightPane?.channelId));
    await tester.tap(find.bySemanticsLabel(RegExp('Dev Hangout')).first, warnIfMissed: false);
    await beat(tester);
    final server = c.read(splitViewProvider).rightPane?.serverId;
    await leave(tester, c);
    expect(server, kServerId2);
    expect(opened.toSet(), {'b1'});
  });

  // Its place is counted over the channels and categories left out above it too.
  for (final (pane, hides, last, all) in [
    (0, ['a2'], 'Day', ['Town', 'a1', 'Late', 'a2', 'Day', 'a3']),
    (1, ['b1', 'b2'], 'Cellar', ['Reading', 'b1', 'b2', 'Cellar', 'b3']),
  ]) {
    final side = pane == 0 ? 'left' : 'right';
    final server = pane == 0 ? kServerId1 : kServerId2;
    testWidgets('under a hidden category, each edit of one on the $side hits it', (tester) async {
      marked.addAll(hides);
      final c = await pumpSplit(tester, channel: 'b3');
      Future<void> pick(String category, String row) async {
        await rightClick(tester, inPane(pane, category));
        await tester.tap(find.text(row));
        await beat(tester);
      }

      await pick(last, 'Set access for all channels');
      await tester.tap(find.byType(HollowToggle).first);
      await beat(tester);
      await tester.tap(find.text('Admin+').first);
      await beat(tester);
      await tester.tap(find.text('Apply to 1'));
      await beat(tester);
      expect(visibilityWrites, ['$server ${all.last} admin']);

      await pick(last, 'Rename category');
      await tester.enterText(find.byType(EditableText).last, 'Noon');
      await tester.tap(find.text('Rename').last);
      await beat(tester);
      final renamed = [for (final i in all) i == last ? 'Noon' : i];
      expect(writes.last.$2, renamed);

      await pick('Noon', 'Create channel here');
      await tester.enterText(find.byType(EditableText).last, 'poems');
      await tester.pump();
      await tester.tap(find.text('Create').last);
      await beat(tester);
      expect(writes.last.$2, [...renamed, 'new']);
      // Past the write's own shield, the server's word of the new channel.
      await tester.pump(const Duration(seconds: 2));
      await changed(tester, c, server);
      await c.read(channelListProvider.notifier).loadForServer(kServerId1);
      await beat(tester);

      await pick('Noon', 'Delete category');
      await tester.tap(find.text('Delete').last);
      await beat(tester);
      expect(writes.last.$2, [...renamed, 'new']..remove('Noon'));
      expect({for (final w in writes) w.$1}, {server});
      await leave(tester, c);
    });
  }

  // Never the last one open there, hidden since.
  for (final (what, mode) in [
    ('path 12: the strip opens a server on a channel it lists', LayoutMode.classic),
    ('path 13: the dock opens a server on a channel it lists', LayoutMode.dock),
  ]) {
    testWidgets(what, (tester) async {
      _mode = mode;
      addTearDown(() => _mode = LayoutMode.dock);
      final c = await pumpShell(tester);
      marked.add('b3');
      await c.read(ageGateProvider.notifier).load();
      c.read(lastChannelPerServerProvider.notifier).state = {kServerId2: 'b3'};
      // Every channel it opened on the way: the shell moves off a hidden one at
      // once, so where it ends says nothing.
      final opened = <String?>[];
      c.listen(selectedChannelProvider, (_, id) => opened.add(id));
      await tester.tap(find.bySemanticsLabel(RegExp('Dev Hangout')).first,
          warnIfMissed: false);
      await beat(tester);
      final server = c.read(selectedServerProvider);
      await leave(tester, c);
      expect(server, kServerId2);
      expect(opened, ['b1']);
    });
  }
}
