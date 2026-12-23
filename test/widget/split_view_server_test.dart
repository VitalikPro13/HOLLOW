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
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/channel_layout.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/models/strip_item.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/composer_insert_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/layout_provider.dart';
import 'package:hollow/src/core/providers/selected_peer_provider.dart';
import 'package:hollow/src/core/providers/server_banner_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/providers/split_view_provider.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/identity.dart';
import 'package:hollow/src/rust/api/recovery.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/chat/chat_pane.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';
import 'package:hollow/src/ui/shell/hollow_shell.dart';
import 'package:hollow/src/ui/shell/user_context_menu.dart';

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
          channelType: 'text',
          visibility: 'everyone',
          posting: 'everyone',
          slowMode: 0,
          mediaOnly: false,
          visibilityLabels: const [],
          postingLabels: const [],
          meCanSee: !unseen.contains(e.key),
          meCanPost: true,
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
      {String? left = _a, bool split = true}) async {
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
}
