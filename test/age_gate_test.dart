// Age-restricted servers on phones (t14-agegate): every Dart surface follows the
// hidden set Rust computes, and a phone that hides them never consents to one.
import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/duress_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/services/push_notification_service.dart';
import 'package:hollow/src/core/providers/gif_provider.dart';
import 'package:hollow/src/core/providers/mention_preview_provider.dart';
import 'package:hollow/src/core/providers/pending_join_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/rust/api/age_gate.dart' show AgeGateFfi;
import 'package:hollow/src/rust/api/crdt.dart';
import 'package:hollow/src/rust/api/identity.dart' as identity_api;
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/mobile/mobile_shell.dart' show debugPushTapsOnHost;
import 'package:hollow/src/ui/settings/network_section.dart';
import 'package:hollow/src/ui/settings/pages/network_page.dart';
import 'package:hollow/src/ui/dialogs/age_gate_dialogs.dart' show kAgeRestrictedTitle;
import 'package:hollow/src/ui/settings/settings_place.dart' show settingsSearchHits;
import 'package:hollow/src/ui/settings/storage_section.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_route.dart';

import 'helpers/test_app.dart';

/// What Rust lists; every other FFI call stays pending.
class _Api implements RustLibApi {
  List<ServerFfi> servers = const [];

  /// Answers to the gate reads, in the order the reads were made; null = pending.
  final List<Completer<AgeGateFfi>> gateReads = [];
  final List<Completer<List<String>>> hiddenReads = [];

  @override
  Future<AgeGateFfi> crateApiAgeGateAgeGateStatus() {
    final c = Completer<AgeGateFfi>();
    gateReads.add(c);
    return c.future;
  }

  @override
  Future<List<String>> crateApiAgeGateAgeHiddenServers() {
    final c = Completer<List<String>>();
    hiddenReads.add(c);
    return c.future;
  }

  /// The channels Rust hides as NSFW.
  List<String> hiddenChannels = const [];

  @override
  Future<List<String>> crateApiAgeGateNsfwHiddenChannels(
          {String? serverId}) async =>
      hiddenChannels;

  @override
  Future<List<ServerFfi>> crateApiCrdtGetJoinedServers() async => servers;

  @override
  Future<List<ChannelFfi>> crateApiCrdtGetServerChannels(
          {required String serverId}) async =>
      channels;

  List<ChannelFfi> channels = const [];

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

final _api = _Api();

class _Gate extends AgeGateNotifier {
  _Gate(this.initial);
  final AgeGateState initial;

  @override
  AgeGateState build() => initial;

  @override
  Future<void> load() async {}
}

/// A closed phone's gate whose load reads what Rust says now: [rustHidden].
class _SettlingGate extends AgeGateNotifier {
  _SettlingGate(this.initial);
  final AgeGateState initial;
  Set<String> rustHidden = const {};

  @override
  AgeGateState build() => initial;

  @override
  Future<void> load() async {
    state = AgeGateState(allowedHere: false, hidden: rustHidden, held: state.held);
  }
}

const _closed = AgeGateState(allowedHere: false, hidden: {'hidden'});
const _open = AgeGateState(allowedHere: true);

ServerFfi _server(String id, {bool nsfw = false}) => ServerFfi(
    serverId: id, name: id, memberCount: 2, channelCount: 1, isNsfw: nsfw, heldOut: false, restoring: false);

ProviderContainer _container(AgeGateState gate,
    {AgeGateMode mode = AgeGateMode.phoneRemote, List<Override> extra = const []}) {
  final c = ProviderContainer(overrides: [
    ageGateModeProvider.overrideWithValue(mode),
    ageGateProvider.overrideWith(() => _Gate(gate)),
    ...extra,
  ]);
  addTearDown(c.dispose);
  return c;
}

ProviderContainer _settling(_SettlingGate gate) {
  final c = ProviderContainer(overrides: [
    ageGateModeProvider.overrideWithValue(AgeGateMode.phoneRemote),
    ageGateProvider.overrideWith(() => gate),
  ]);
  addTearDown(c.dispose);
  return c;
}

class _RRating extends GifRatingNotifier {
  @override
  String build() => 'r';
}

void main() {
  setUpAll(() => RustLib.initMock(api: _api));

  test('a closed phone lists neither a server Rust hides nor one flagged 18+',
      () async {
    _api.servers = [_server('clean'), _server('flagged', nsfw: true)];
    final c = _container(_closed);
    await c.read(serverListProvider.notifier).loadFromDb();
    expect(c.read(serverListProvider).keys, ['clean']);

    final open = _container(_open, mode: AgeGateMode.desktop);
    await open.read(serverListProvider.notifier).loadFromDb();
    expect(open.read(serverListProvider).keys, containsAll(['clean', 'flagged']));
  });

  test('a server a sibling joined waits for Rust to list it on a closed phone',
      () async {
    _api.servers = const [];
    final c = _container(_closed);
    c.read(serverListProvider.notifier).onServerCreated('new', 'Adult');
    await Future<void>.delayed(Duration.zero);
    expect(c.read(serverListProvider), isEmpty);

    final open = _container(_open, mode: AgeGateMode.desktop);
    open.read(serverListProvider.notifier).onServerCreated('new', 'Adult');
    expect(open.read(serverListProvider).keys, ['new']);
  });

  // b15-joinfix: a settle reaches Rust's list and the hidden set together, so the
  // tile never waits for the next AgeGateChanged.
  test('a server Rust lists after its settle shows at once on a closed phone',
      () async {
    final gate =
        _SettlingGate(const AgeGateState(allowedHere: false, hidden: {'new'}));
    final c = _settling(gate);
    gate.rustHidden = const {};
    _api.servers = [_server('new')];
    await c.read(serverListProvider.notifier).onServerUpdated('new');
    expect(c.read(serverListProvider).keys, ['new'],
        reason: 'the stale hidden set kept a server Rust lists off the tab');

    // Rust still hides it: the fresh read keeps it off, the flag too.
    gate.rustHidden = const {'held'};
    _api.servers = [_server('held'), _server('flagged', nsfw: true)];
    await c.read(serverListProvider.notifier).onServerUpdated('held');
    await c.read(serverListProvider.notifier).onServerUpdated('flagged');
    expect(c.read(serverListProvider).keys, ['new']);
  });

  test('our join on a closed phone keeps its joining row until Rust lists it',
      () async {
    final gate =
        _SettlingGate(const AgeGateState(allowedHere: false, hidden: {'new'}));
    final c = _settling(gate);
    c.read(pendingJoinsProvider.notifier).joining('new');
    gate.rustHidden = const {};
    _api.servers = [_server('new')];
    applyServerJoined(c.read,
        serverId: 'new', name: 'new', quiet: false, fromSibling: false);
    expect(c.read(pendingJoinsProvider)['new']?.isJoining, isTrue,
        reason: 'the row went before anything showed the server');
    await pumpEventQueue();
    expect(c.read(serverListProvider).keys, ['new']);
    expect(c.read(pendingJoinsProvider), isEmpty,
        reason: 'the listed server replaces its row');
  });

  test('an older gate read landing last never replaces a newer one', () async {
    final c = ProviderContainer(overrides: [
      ageGateModeProvider.overrideWithValue(AgeGateMode.phoneRemote),
    ]);
    addTearDown(c.dispose);
    _api.gateReads.clear();
    _api.hiddenReads.clear();
    AgeGateFfi gate(bool allowed) => AgeGateFfi(
        platform: 'ios', phonesAllow: allowed, localAllow: false, allowedHere: allowed, asked: false,
        showNsfwChannels: false);
    final notifier = c.read(ageGateProvider.notifier);
    final older = notifier.load();
    await pumpEventQueue();
    final newer = notifier.load();
    await pumpEventQueue();
    // The newer read (our computer's OFF) answers first, the older one after it.
    _api.gateReads[1].complete(gate(false));
    await pumpEventQueue();
    _api.hiddenReads.last.complete(['adult']);
    await newer;
    _api.gateReads[0].complete(gate(true));
    await pumpEventQueue();
    _api.hiddenReads.last.complete(const []);
    await older;
    expect(c.read(ageGateProvider).allowedHere, isFalse);
    expect(c.read(ageGateProvider).hidden, {'adult'},
        reason: 'a stale read put an 18+ server back');
  });

  test('a hidden server counts no unread and keeps no mention preview', () {
    final c = _container(_closed);
    final unread = c.read(unreadProvider.notifier);
    unread.onChannelMessage('hidden', 'ch', 'm1', false, isMention: true);
    expect(c.read(unreadProvider).channelUnreadCounts, isEmpty);
    unread.onChannelMessage('shown', 'ch', 'm2', false);
    expect(c.read(unreadProvider).channelUnreadCounts, {'shown:ch': 1});
    unread.dropServers({'shown'});
    expect(c.read(unreadProvider).channelUnreadCounts, isEmpty);

    final previews = c.read(mentionPreviewProvider.notifier);
    previews.record(MentionPreview(
        serverId: 'hidden', channelId: 'ch', senderId: 'x', text: 't', at: DateTime(2026)));
    previews.dropServers({'hidden'});
    expect(c.read(mentionPreviewProvider), isEmpty);
  });

  test('an iPhone with the gate closed never asks Klipy for R, DMs included', () {
    final phone = _container(_closed,
        extra: [gifRatingProvider.overrideWith(_RRating.new)]);
    expect(phone.read(gifRatingHereProvider), 'pg-13');
    final allowed = _container(const AgeGateState(allowedHere: true),
        extra: [gifRatingProvider.overrideWith(_RRating.new)]);
    expect(allowed.read(gifRatingHereProvider), 'r');
    final desktop = _container(_open,
        mode: AgeGateMode.desktop,
        extra: [gifRatingProvider.overrideWith(_RRating.new)]);
    expect(desktop.read(gifRatingHereProvider), 'r');
  });

  Future<void> pumpWith(WidgetTester tester, AgeGateMode mode,
      AgeGateState gate, Widget child, {List<Override> extra = const []}) async {
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        ageGateModeProvider.overrideWithValue(mode),
        ageGateProvider.overrideWith(() => _Gate(gate)),
        ...extra,
      ]),
      child: MaterialApp(
        navigatorKey: hollowNavigatorKey,
        theme: HollowThemeData.dark(),
        home: Scaffold(body: SingleChildScrollView(child: child)),
      ),
    ));
    await tester.pump();
  }

  testWidgets('an 18+ consent ask on a closed phone shows why, never consent',
      (tester) async {
    await pumpWith(tester, AgeGateMode.phoneRemote, _closed, const SizedBox());
    final container = ProviderScope.containerOf(
        tester.element(find.byType(SizedBox).first));
    container.read(eventStreamProvider.notifier).debugDispatch(
        const NetworkEvent.twitchJoinRejected(
            serverId: 'srv', reason: 'nsfw_confirm:Adult'));
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.text(kAgeRestrictedTitle), findsOneWidget);
    expect(find.text('Sensitive content warning'), findsNothing);
    expect(find.text('Open settings'), findsNothing, reason: 'no setting on an iPhone');
  });

  testWidgets('a sideloaded Android phone points at its own setting',
      (tester) async {
    await pumpWith(tester, AgeGateMode.phoneLocal, _closed, const SizedBox());
    final container = ProviderScope.containerOf(
        tester.element(find.byType(SizedBox).first));
    container.read(eventStreamProvider.notifier).debugDispatch(
        const NetworkEvent.twitchJoinRejected(
            serverId: 'srv', reason: 'nsfw_confirm:Adult'));
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.text('Open settings'), findsOneWidget);
    expect(find.text('Sensitive content warning'), findsNothing);
  });

  testWidgets('a computer still asks for consent', (tester) async {
    await pumpWith(tester, AgeGateMode.desktop, _open, const SizedBox());
    final container = ProviderScope.containerOf(
        tester.element(find.byType(SizedBox).first));
    container.read(eventStreamProvider.notifier).debugDispatch(
        const NetworkEvent.twitchJoinRejected(
            serverId: 'srv', reason: 'nsfw_confirm:Adult'));
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.text('Sensitive content warning'), findsOneWidget);
  });

  testWidgets("a hidden server's voice room is left when the gate closes on it",
      (tester) async {
    final rooms = <String, _InRoom>{};
    for (final room in ['hidden', 'conf:meet', 'shown']) {
      await tester.pumpWidget(const SizedBox());
      await pumpWith(tester, AgeGateMode.phoneRemote,
          const AgeGateState(allowedHere: false, hidden: {'hidden', 'conf:meet'}),
          const SizedBox(),
          extra: [voiceChannelProvider.overrideWith(() => rooms[room] = _InRoom(room))]);
      final container = ProviderScope.containerOf(
          tester.element(find.byType(SizedBox).first));
      container.read(voiceChannelProvider);
      container.read(eventStreamProvider.notifier).debugDispatch(
          const NetworkEvent.ageGateChanged(allowed: false));
      await tester.pump(const Duration(milliseconds: 400));
    }
    expect(rooms['hidden']!.leaves, 1, reason: 'its audio and video would keep playing');
    expect(rooms['conf:meet']!.leaves, 0, reason: 'a meeting is never left this way');
    expect(rooms['shown']!.leaves, 0, reason: 'control');
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 10));
  });

  testWidgets('the storage page names no hidden server', (tester) async {
    BigInt b(int n) => BigInt.from(n);
    final usage = storage_api.StorageBreakdown(
      totalDbBytes: b(2048),
      totalDiskBytes: b(2048),
      vaultCacheBytes: BigInt.zero,
      vaultShardBytes: BigInt.zero,
      assetBlobBytes: BigInt.zero,
      assetBlobCount: 0,
      serverMessageCount: 0,
      partialBytes: BigInt.zero,
      partialCount: 0,
      serverMediaBytes: BigInt.zero,
      keptMediaBytes: BigInt.zero,
      contexts: [
        for (final sid in ['hiddensv', 'shownsrv'])
          storage_api.StorageContextUsage(
              contextType: 'channel', contextId: '$sid:general', bytesDb: b(1024), fileCount: 1),
      ],
    );
    await pumpWith(tester, AgeGateMode.phoneRemote,
        const AgeGateState(allowedHere: false, hidden: {'hiddensv'}),
        const StorageBreakdownView(),
        extra: [storageBreakdownProvider.overrideWith((ref) async => usage)]);
    await tester.pump();
    await tester.tap(find.text('Show'));
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.textContaining('shownsrv'), findsOneWidget, reason: 'control');
    expect(find.textContaining('hiddensv'), findsNothing);
  });

  test("an iPhone's settings search has no age-restricted entry", () {
    bool lists(AgeGateMode mode) =>
        settingsSearchHits('adult', mode).any((e) => e.label.startsWith('Allow NSFW'));
    expect(lists(AgeGateMode.phoneRemote), isFalse);
    expect(lists(AgeGateMode.phoneLocal), isTrue);
    expect(lists(AgeGateMode.desktop), isTrue);
  });

  testWidgets('a hidden server posts no unread from a live message',
      (tester) async {
    await pumpWith(tester, AgeGateMode.phoneRemote, _closed, const SizedBox());
    final container = ProviderScope.containerOf(
        tester.element(find.byType(SizedBox).first));
    container.read(eventStreamProvider.notifier).debugDispatch(
        const NetworkEvent.channelMessageReceived(
            serverId: 'hidden',
            channelId: 'ch',
            fromPeer: 'someone',
            text: '@everyone hi',
            timestamp: 1,
            messageId: 'm1',
            replyToMid: '',
            mentionsMe: true,
            duplicate: false,
            isOwn: false));
    await tester.pump();
    expect(container.read(unreadProvider).channelUnreadCounts, isEmpty);
    expect(container.read(mentionPreviewProvider), isEmpty);
  });

  testWidgets('Settings: the computer row, the Android toggle, nothing on iPhone',
      (tester) async {
    await pumpWith(tester, AgeGateMode.phoneRemote, _closed,
        const NsfwSection());
    expect(find.textContaining('NSFW'), findsNothing);

    await pumpWith(tester, AgeGateMode.phoneLocal, _closed,
        const NsfwSection());
    expect(find.text('Allow NSFW on this phone'), findsOneWidget);
    expect(find.textContaining('hides NSFW'), findsOneWidget);

    await tester.pumpWidget(const SizedBox());
    await pumpWith(tester, AgeGateMode.phoneLocal,
        const AgeGateState(allowedHere: true, localAllow: true),
        const NsfwSection());
    expect(find.textContaining('hides NSFW'), findsNothing,
        reason: 'it hides nothing once the person allowed it');
    expect(find.textContaining('can show NSFW'), findsOneWidget);

    await tester.pumpWidget(const SizedBox());
    await pumpWith(tester, AgeGateMode.desktop,
        const AgeGateState(allowedHere: true, phonesAllow: true),
        const NsfwSection());
    expect(find.textContaining('phones hide NSFW'), findsNothing,
        reason: 'they hide nothing once the person allowed it');
    expect(find.textContaining('phones can show NSFW'), findsOneWidget);

    await tester.pumpWidget(const SizedBox());
    await pumpWith(tester, AgeGateMode.desktop, _open,
        const NsfwSection());
    expect(find.textContaining('phones hide NSFW'), findsOneWidget);
    expect(find.text('Allow NSFW on my phones'), findsOneWidget);
    await tester.tap(find.byType(HollowToggle).last);
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.text('Allow NSFW on your phones?'), findsOneWidget,
        reason: 'turning it on asks first');
  });

  testWidgets("an iPhone's Network page has no empty age-restricted slot",
      (tester) async {
    await pumpWith(tester, AgeGateMode.phoneRemote, _closed,
        const NetworkSettingsPage());
    expect(find.byType(NsfwSection), findsNothing,
        reason: 'an empty child still gets a divider on each side');

    await pumpWith(tester, AgeGateMode.desktop, _open,
        const NetworkSettingsPage());
    expect(find.byType(NsfwSection), findsOneWidget,
        reason: 'control: a computer keeps it');
  });

  testWidgets('a banner tap never opens a hidden server', (tester) async {
    debugPushTapsOnHost = true;
    addTearDown(() => debugPushTapsOnHost = false);
    await pumpHollowMobile(tester, extraOverrides: [
      ageGateModeProvider.overrideWithValue(AgeGateMode.phoneRemote),
      ageGateProvider.overrideWith(
          () => _Gate(const AgeGateState(allowedHere: false, hidden: {'hidden'}))),
    ]);
    final container =
        ProviderScope.containerOf(tester.element(find.byType(MaterialApp)));
    PushNotificationService.debugDeliverOpenChannel('hidden', 'ch');
    await tester.pump(const Duration(milliseconds: 300));
    expect(container.read(selectedServerProvider), isNull);
    PushNotificationService.debugDeliverOpenChannel('shown', 'ch');
    await tester.pump(const Duration(milliseconds: 300));
    expect(container.read(selectedServerProvider), 'shown', reason: 'control');
  });

  testWidgets("a banner tap before Dart read the gate asks Rust", (tester) async {
    debugPushTapsOnHost = true;
    debugServerAgeHiddenNow = (sid) async => sid == 'hidden';
    addTearDown(() {
      debugPushTapsOnHost = false;
      debugServerAgeHiddenNow = null;
    });
    await pumpHollowMobile(tester, extraOverrides: [
      ageGateModeProvider.overrideWithValue(AgeGateMode.phoneRemote),
      ageGateProvider.overrideWith(() => _Gate(const AgeGateState(allowedHere: false))),
    ]);
    final container =
        ProviderScope.containerOf(tester.element(find.byType(MaterialApp)));
    PushNotificationService.debugDeliverOpenChannel('hidden', 'ch');
    await tester.pump(const Duration(milliseconds: 300));
    expect(container.read(selectedServerProvider), isNull);
    PushNotificationService.debugDeliverOpenChannel('shown', 'ch');
    await tester.pump(const Duration(milliseconds: 300));
    expect(container.read(selectedServerProvider), 'shown', reason: 'control');
  });

  // Access can go while a banner waits on the lock screen, and a push can name any
  // channel of the server for its tap: neither opens one we may not see.
  testWidgets('a banner tap opens no channel we may not see', (tester) async {
    debugPushTapsOnHost = true;
    ChannelFfi channel(String id, {required bool seen}) => ChannelFfi(
        channelId: id, name: id, category: '', channelType: 'text', visibility: 'everyone',
        posting: 'everyone', slowMode: 0, mediaOnly: false, visibilityLabels: const [],
        postingLabels: const [], meCanSee: seen, meCanPost: seen, chatOpen: true, voiceChat: '',
        nsfw: false, nsfwHidden: false);
    _api.channels = [channel('open', seen: true), channel('layoffs', seen: false)];
    addTearDown(() {
      debugPushTapsOnHost = false;
      _api.channels = const [];
    });
    await pumpHollowMobile(tester, extraOverrides: [
      ageGateModeProvider.overrideWithValue(AgeGateMode.desktop),
      ageGateProvider.overrideWith(() => _Gate(_open)),
    ]);
    final container =
        ProviderScope.containerOf(tester.element(find.byType(MaterialApp)));
    PushNotificationService.debugDeliverOpenChannel('crew', 'layoffs');
    await tester.pump(const Duration(milliseconds: 300));
    expect(container.read(selectedChannelProvider), isNull);
    expect(find.byType(MobileChatRoute, skipOffstage: false), findsNothing);
    expect(find.byType(MobileServerRoute, skipOffstage: false), findsOneWidget);
    PushNotificationService.debugDeliverOpenChannel('crew', 'open');
    await tester.pump(const Duration(milliseconds: 300));
    expect(container.read(selectedChannelProvider), 'open', reason: 'control');
  });

  for (final (what, gate, shown) in [
    ('hides', const AgeGateState(allowedHere: true), false),
    ('may not show', _closed, false),
    ('shows', const AgeGateState(allowedHere: true, showNsfwChannels: true), true),
  ]) {
    testWidgets('path 19: a banner tap on an NSFW channel this phone $what',
        (tester) async {
      debugPushTapsOnHost = true;
      _api.channels = [
        ChannelFfi(
            channelId: 'dark', name: 'after-dark', category: '', channelType: 'text',
            visibility: 'everyone', posting: 'everyone', slowMode: 0, mediaOnly: false,
            visibilityLabels: const [], postingLabels: const [], meCanSee: shown,
            meCanPost: shown, chatOpen: true, voiceChat: '', nsfw: true, nsfwHidden: !shown),
      ];
      addTearDown(() {
        debugPushTapsOnHost = false;
        _api.channels = const [];
      });
      await pumpHollowMobile(tester, extraOverrides: [
        ageGateModeProvider.overrideWithValue(AgeGateMode.phoneRemote),
        ageGateProvider.overrideWith(() => _Gate(gate)),
      ]);
      final container =
          ProviderScope.containerOf(tester.element(find.byType(MaterialApp)));
      PushNotificationService.debugDeliverOpenChannel('crew', 'dark');
      await tester.pump(const Duration(milliseconds: 300));
      expect(find.byType(MobileServerRoute, skipOffstage: false), findsOneWidget,
          reason: 'the server opens either way');
      expect(find.byType(MobileChatRoute, skipOffstage: false),
          shown ? findsOneWidget : findsNothing);
      expect(container.read(selectedChannelProvider), shown ? 'dark' : null);
      expect(find.textContaining('after-dark', skipOffstage: false),
          shown ? findsWidgets : findsNothing);
    });
  }

  test('no banner names a hidden server or one a closed phone does not list',
      () async {
    final sink = _Sink();
    final c = ProviderContainer(
      overrides: hollowTestOverrides(extra: [
        ageGateModeProvider.overrideWithValue(AgeGateMode.phoneRemote),
        ageGateProvider.overrideWith(() => _Gate(_closed)),
        osNotificationSinkProvider.overrideWithValue(sink),
        identityProtectionProvider.overrideWith((ref) async =>
            const identity_api.ProtectionStatus(
                isEncrypted: false,
                hasPassword: false,
                hasOsKeychain: false,
                osKeychainAvailable: false)),
        serverListProvider.overrideWith(_Listed.new),
      ]),
    );
    addTearDown(c.dispose);
    await c.read(identityProtectionProvider.future);
    c.read(appLifecycleProvider.notifier).state = AppLifecycleState.paused;
    final notify = c.read(systemNotificationProvider.notifier);
    for (final sid in ['hidden', 'unlisted', 'shown']) {
      await notify.notifyChannel(
          serverId: sid, channelId: 'ch', fromPeerId: 'p', text: 'hi', isMention: true);
    }
    expect(sink.servers, ['shown']);
  });
  test('an open phone back from away lists no flagged server until the relay is back',
      () async {
    _api.servers = [_server('clean'), _server('flagged', nsfw: true)];
    final c = _container(_open);
    final list = c.read(serverListProvider.notifier);
    await list.loadFromDb();
    expect(c.read(serverListProvider).keys, containsAll(['clean', 'flagged']));

    c.read(ageGateProvider.notifier).hold();
    expect(c.read(serverListProvider).keys, ['clean'],
        reason: 'gone before the next frame, no database read');
    list.onServerCreated('new', 'Adult');
    expect(c.read(serverListProvider).keys, ['clean'],
        reason: 'a join seen while held waits for Rust');

    c.read(ageGateProvider.notifier).release();
    await Future<void>.delayed(Duration.zero);
    expect(c.read(serverListProvider).keys, containsAll(['clean', 'flagged']));

    final desk = _container(_open, mode: AgeGateMode.desktop);
    desk.read(ageGateProvider.notifier).hold();
    expect(desk.read(ageGateProvider).held, isFalse, reason: 'a computer never holds');
  });
  test('a phone held in the background still names an 18+ server it allows',
      () async {
    _api.servers = [_server('flagged', nsfw: true)];
    final sink = _Sink();
    final c = _container(_open, extra: [
      osNotificationSinkProvider.overrideWithValue(sink),
      identityProtectionProvider.overrideWith((ref) async =>
          const identity_api.ProtectionStatus(
              isEncrypted: false,
              hasPassword: false,
              hasOsKeychain: false,
              osKeychainAvailable: false)),
    ]);
    await c.read(identityProtectionProvider.future);
    await c.read(serverListProvider.notifier).loadFromDb();
    c.read(ageGateProvider.notifier).hold();
    c.read(appLifecycleProvider.notifier).state = AppLifecycleState.paused;
    expect(c.read(serverListProvider).keys, isEmpty, reason: 'setup: held off the list');
    await c.read(systemNotificationProvider.notifier).notifyChannel(
        // A mention: a server never set notifies mentions only (0.14.1).
        serverId: 'flagged', channelId: 'ch', fromPeerId: 'p', text: 'hi', isMention: true);
    expect(sink.names, ['flagged'],
        reason: 'the hold is about the screen, a live wake still names the server');

    final hidden = _container(_closed);
    await hidden.read(serverListProvider.notifier).loadFromDb();
    expect(hidden.read(serverListProvider.notifier).nameOf('flagged'), isNull,
        reason: 'a server the gate hides is never named');
  });
  test('a channel wake of an 18+ server with nothing read shows no banner', () {
    bool shows({bool fetched = false, bool posted = false, bool adult = false, String level = 'all'}) =>
        channelWakeShowsFallback(
            fetched: fetched, posted: posted, ageRestricted: adult, notifLevel: level);
    expect(shows(), isTrue, reason: 'an unread wake of a normal server');
    expect(shows(adult: true), isFalse,
        reason: 'an unread 18+ wake named its server');
    expect(shows(posted: true), isFalse);
    expect(shows(fetched: true), isFalse, reason: 'a fetch that found nothing new');
    expect(shows(level: 'mentions'), isFalse);
  });
}

class _Sink extends OsNotificationSink {
  final servers = <String>[];
  final names = <String>[];

  @override
  bool get isMobile => true;

  @override
  dynamic noSuchMethod(Invocation invocation) async =>
      servers.add('other:${invocation.memberName}');

  @override
  Future<void> mobileChannel({
    required String serverId,
    required String channelId,
    required String serverName,
    required String channelName,
    required String senderName,
    required String messageId,
    required String text,
  }) async {
    servers.add(serverId);
    names.add(serverName);
  }
}

class _InRoom extends VoiceChannelNotifier {
  _InRoom(this.serverId);
  final String serverId;
  int leaves = 0;

  @override
  VoiceChannelState build() =>
      VoiceChannelState(currentServerId: serverId, currentChannelId: 'vc');

  @override
  Future<void> leaveChannel() async {
    leaves++;
    state = const VoiceChannelState();
  }
}

class _Listed extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => const {
        'shown': ServerInfo(serverId: 'shown', name: 'S', memberCount: 2, channelCount: 1),
        'hidden': ServerInfo(serverId: 'hidden', name: 'H', memberCount: 2, channelCount: 1),
      };
}
