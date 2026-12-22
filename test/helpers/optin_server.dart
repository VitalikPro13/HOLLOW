import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/node_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/age_gate.dart' show AgeGateFfi;
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/identity.dart' show ProtectionStatus;
import 'package:hollow/src/rust/api/storage.dart'
    show ChannelSeen, SettingEntry, UnreadMentionCount;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/mobile_server_settings_route.dart';
import 'package:hollow/src/ui/server_settings/pages/members_page.dart';
import 'package:hollow/src/ui/server_settings/server_settings_place.dart';

import 'test_app.dart';
import 'test_data.dart';

crdt_api.LabelFfi optinLabel(String id, String name, String color,
        {bool access = false}) =>
    crdt_api.LabelFfi(labelId: id, name: name, color: color, access: access);

/// One server behind the FFI, as Rust answers about it: labels, who has them,
/// gates, and what WE may see and post in. Writes land at once; the UI hears of
/// them through [OptinServer.updated], as a ServerUpdated event tells it.
class OptinServer implements RustLibApi {
  String role;

  /// Every write, as "assign games".
  final List<String> calls = [];

  /// The app's log lines; every event toast writes one.
  final List<String> logged = [];

  /// Fails the next writes, or refuses them: Rust says no only by an event, which
  /// reaches [onError].
  bool failWrites = false;
  bool refuseWrites = false;
  bool failChannels = false;
  void Function(String message)? onError;

  /// The node is busy: writes queue until [landSlow].
  bool slowWrites = false;
  final List<void Function()> _slow = [];

  /// The next write, or the next read of the members, waits for these.
  Completer<void>? holdWrite;

  /// Channels marked NSFW, and what this device answers of them.
  final Set<String> marked = {};
  bool allowsNsfw = true;
  bool showsNsfw = false;

  /// Servers this device hides whole.
  final Set<String> hiddenServers = {};

  /// Reads that throw: the hidden set, the gate's status.
  bool failHidden = false;
  bool failStatus = false;

  /// The 18+ gate closing takes the switch back with it, as Rust does.
  void closeGate() {
    allowsNsfw = false;
    showsNsfw = false;
  }
  bool get _hides => !(allowsNsfw && showsNsfw);
  String layout = '[]';

  /// Posts since the person last read, per channel.
  final Map<String, int> unread = {};
  Completer<void>? holdMembers;

  void landSlow() {
    for (final land in _slow) {
      land();
    }
    _slow.clear();
  }

  final Map<String, crdt_api.LabelFfi> labels = {};
  final Map<String, Set<String>> has = {};
  final Map<String, crdt_api.ChannelFfi> channels = {};

  OptinServer({this.role = 'member'}) {
    has[kLocalPeerId] = {};
    has['p_nova'] = {};
    has['p_kestrel'] = {};
  }

  Set<String> get mine => has[kLocalPeerId]!;

  void channel(String id, String name,
      {List<String> see = const [],
      List<String> post = const [],
      String type = 'text'}) {
    channels[id] = crdt_api.ChannelFfi(
      channelId: id,
      name: name,
      channelType: type,
      visibility: see.isEmpty ? 'everyone' : 'admin',
      posting: post.isEmpty ? 'everyone' : 'admin',
      slowMode: 0,
      mediaOnly: false,
      visibilityLabels: see,
      postingLabels: post,
      meCanSee: true,
      meCanPost: true,
      chatOpen: true,
      voiceChat: 'server',
      nsfw: false,
      nsfwHidden: false,
    );
  }

  bool _passes(String tier, List<String> gate) =>
      role == 'owner' ||
      role == 'admin' ||
      (gate.isEmpty ? tier == 'everyone' : gate.any(mine.contains));

  Future<void> _write(String call, void Function() land) async {
    calls.add(call);
    final hold = holdWrite;
    holdWrite = null;
    if (hold != null) await hold.future;
    if (failWrites) throw 'Node is not running';
    if (refuseWrites) {
      onError?.call('Permission denied: cannot manage labels');
    } else if (slowWrites) {
      _slow.add(land);
    } else {
      land();
    }
  }

  @override
  Future<List<crdt_api.ChannelFfi>> crateApiCrdtGetServerChannels(
          {required String serverId}) async =>
      failChannels
          ? throw 'Message store is not open'
          : [
              for (final c in channels.values)
                crdt_api.ChannelFfi(
                  channelId: c.channelId,
                  name: c.name,
                  channelType: c.channelType,
                  visibility: c.visibility,
                  posting: c.posting,
                  slowMode: c.slowMode,
                  mediaOnly: c.mediaOnly,
                  visibilityLabels: c.visibilityLabels,
                  postingLabels: c.postingLabels,
                  meCanSee: _passes(c.visibility, c.visibilityLabels) &&
                      !(marked.contains(c.channelId) && _hides),
                  meCanPost: _passes(c.posting, c.postingLabels) &&
                      !(marked.contains(c.channelId) && _hides),
                  chatOpen: c.chatOpen,
                  voiceChat: c.voiceChat,
                  nsfw: marked.contains(c.channelId),
                  nsfwHidden: _passes(c.visibility, c.visibilityLabels) &&
                      marked.contains(c.channelId) &&
                      _hides,
                ),
            ];

  @override
  Future<void> crateApiCrdtSetChannelNsfw(
      {required String serverId,
      required String channelId,
      required bool nsfw}) async {
    if (failNsfw) throw 'Node is not running';
    if (refuseNsfw || slowNsfw) return;
    return _write('nsfw $channelId $nsfw',
        () => nsfw ? marked.add(channelId) : marked.remove(channelId));
  }

  /// A mark that throws, that Rust refuses by an event alone, or that never lands.
  bool failNsfw = false;
  bool refuseNsfw = false;
  bool slowNsfw = false;

  int _made = 0;

  @override
  Future<String> crateApiCrdtCreateChannel(
      {required String serverId,
      required String name,
      String? category,
      required String channelType}) async {
    final id = 'new${_made++}';
    await _write('create $id', () => channel(id, name, type: channelType));
    return id;
  }

  @override
  Future<void> crateApiCrdtRemoveChannel(
          {required String serverId, required String channelId}) =>
      _write('remove $channelId', () => channels.remove(channelId));

  @override
  Future<List<String>> crateApiAgeGateNsfwHiddenChannels(
          {String? serverId}) async =>
      failHidden
          ? throw 'Message store is not open'
          : [if (_hides) for (final c in marked) '$kServerId1:$c'];

  @override
  Future<AgeGateFfi> crateApiAgeGateAgeGateStatus() async => failStatus
      ? throw 'Message store is not open'
      : AgeGateFfi(
      platform: 'ios',
      phonesAllow: allowsNsfw,
      localAllow: false,
      allowedHere: allowsNsfw,
      asked: true,
      showNsfwChannels: !_hides);

  @override
  Future<List<crdt_api.ServerFfi>> crateApiCrdtGetJoinedServers() async =>
      failChannels
          ? throw 'Message store is not open'
          : const [
              crdt_api.ServerFfi(
                  serverId: kServerId1,
                  name: 'Test Server',
                  memberCount: 5,
                  channelCount: 3,
                  isNsfw: false,
                  heldOut: false,
                  restoring: false),
            ];

  @override
  Future<List<String>> crateApiAgeGateAgeHiddenServers() async =>
      hiddenServers.toList();

  @override
  Future<void> crateApiAgeGateSetShowNsfwChannels({required bool on_}) async {
    calls.add('show nsfw $on_');
    showsNsfw = on_;
  }

  @override
  Future<String> crateApiCrdtGetChannelLayout({required String serverId}) async =>
      layout;

  @override
  Future<void> crateApiCrdtUpdateChannelLayout(
      {required String serverId, required String layoutJson}) async {
    calls.add('layout');
    layout = layoutJson;
  }

  @override
  Future<List<SettingEntry>> crateApiStorageLoadSettingsWithPrefix(
          {required String prefix}) async =>
      const [];

  @override
  Future<List<UnreadMentionCount>>
      crateApiStorageCountUnreadChannelsWithMentions(
              {required String serverId,
              required String localMaster,
              required List<ChannelSeen> channels}) async =>
          [
            for (final c in channels)
              UnreadMentionCount(
                  total: unread[c.channelId] ?? 0,
                  mentions: unread[c.channelId] ?? 0),
          ];

  @override
  Future<List<crdt_api.LabelFfi>> crateApiCrdtGetServerLabels(
          {required String serverId}) async =>
      labels.values.toList();

  @override
  Future<List<crdt_api.MemberFfi>> crateApiCrdtGetServerMembers(
      {required String serverId}) async {
    final hold = holdMembers;
    holdMembers = null;
    if (hold != null) await hold.future;
    return [
      for (final (id, name, r) in [
        (kLocalPeerId, 'You', role),
        ('p_nova', 'Nova', 'member'),
        ('p_kestrel', 'Kestrel', 'member'),
      ])
        crdt_api.MemberFfi(
          peerId: id,
          displayName: name,
          role: r,
          nickname: name,
          twitchUsername: '',
          labels: [for (final l in has[id]!) ?labels[l]],
        ),
    ];
  }

  @override
  Future<void> crateApiCrdtAssignLabel(
          {required String serverId,
          required String labelId,
          required String peerId}) =>
      _write('assign $labelId', () => has[peerId]!.add(labelId));

  @override
  Future<void> crateApiCrdtUnassignLabel(
          {required String serverId,
          required String labelId,
          required String peerId}) =>
      _write('unassign $labelId', () => has[peerId]!.remove(labelId));

  @override
  Future<void> crateApiCrdtUpdateLabel(
          {required String serverId,
          required String labelId,
          required String name,
          required String color,
          required bool access}) =>
      _write('update $labelId access=$access',
          () => labels[labelId] = optinLabel(labelId, name, color, access: access));

  @override
  Future<void> crateApiCrdtDeleteLabel(
          {required String serverId, required String labelId}) =>
      _write('delete $labelId', () => labels.remove(labelId));

  @override
  Future<void> crateApiCrdtSetChannelVisibility(
          {required String serverId,
          required String channelId,
          required String visibility}) =>
      _write('see $channelId $visibility', () {});

  @override
  Future<void> crateApiCrdtSetChannelPosting(
          {required String serverId,
          required String channelId,
          required String posting}) =>
      _write('post $channelId $posting', () {});

  @override
  Future<void> crateApiCrdtSetChannelVisibilityLabels(
          {required String serverId,
          required String channelId,
          required List<String> labels}) =>
      _write('see $channelId labels=${labels.join(',')}', () {});

  @override
  Future<void> crateApiCrdtSetChannelPostingLabels(
          {required String serverId,
          required String channelId,
          required List<String> labels}) =>
      _write('post $channelId labels=${labels.join(',')}', () {});

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async =>
      logged.add(message);

  /// Anything else never answers, so nothing fails or retries on a timer.
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

/// The one server the tests share; [use] swaps it, since RustLib takes one mock.
class OptinApi implements RustLibApi {
  static final OptinApi _it = OptinApi._();
  static bool _installed = false;
  OptinServer server = OptinServer();
  OptinApi._();

  static void use(OptinServer server) {
    if (!_installed) RustLib.initMock(api: _it);
    _installed = true;
    _it.server = server;
  }

  @override
  Future<List<crdt_api.ChannelFfi>> crateApiCrdtGetServerChannels(
          {required String serverId}) =>
      server.crateApiCrdtGetServerChannels(serverId: serverId);

  @override
  Future<List<crdt_api.LabelFfi>> crateApiCrdtGetServerLabels(
          {required String serverId}) =>
      server.crateApiCrdtGetServerLabels(serverId: serverId);

  @override
  Future<List<crdt_api.MemberFfi>> crateApiCrdtGetServerMembers(
          {required String serverId}) =>
      server.crateApiCrdtGetServerMembers(serverId: serverId);

  @override
  Future<void> crateApiCrdtAssignLabel(
          {required String serverId,
          required String labelId,
          required String peerId}) =>
      server.crateApiCrdtAssignLabel(
          serverId: serverId, labelId: labelId, peerId: peerId);

  @override
  Future<void> crateApiCrdtUnassignLabel(
          {required String serverId,
          required String labelId,
          required String peerId}) =>
      server.crateApiCrdtUnassignLabel(
          serverId: serverId, labelId: labelId, peerId: peerId);

  @override
  Future<void> crateApiCrdtUpdateLabel(
          {required String serverId,
          required String labelId,
          required String name,
          required String color,
          required bool access}) =>
      server.crateApiCrdtUpdateLabel(
          serverId: serverId,
          labelId: labelId,
          name: name,
          color: color,
          access: access);

  @override
  Future<void> crateApiCrdtDeleteLabel(
          {required String serverId, required String labelId}) =>
      server.crateApiCrdtDeleteLabel(serverId: serverId, labelId: labelId);

  @override
  Future<void> crateApiCrdtSetChannelNsfw(
          {required String serverId,
          required String channelId,
          required bool nsfw}) =>
      server.crateApiCrdtSetChannelNsfw(
          serverId: serverId, channelId: channelId, nsfw: nsfw);

  @override
  Future<String> crateApiCrdtCreateChannel(
          {required String serverId,
          required String name,
          String? category,
          required String channelType}) =>
      server.crateApiCrdtCreateChannel(
          serverId: serverId,
          name: name,
          category: category,
          channelType: channelType);

  @override
  Future<void> crateApiCrdtRemoveChannel(
          {required String serverId, required String channelId}) =>
      server.crateApiCrdtRemoveChannel(serverId: serverId, channelId: channelId);

  @override
  Future<List<String>> crateApiAgeGateNsfwHiddenChannels({String? serverId}) =>
      server.crateApiAgeGateNsfwHiddenChannels(serverId: serverId);

  @override
  Future<AgeGateFfi> crateApiAgeGateAgeGateStatus() =>
      server.crateApiAgeGateAgeGateStatus();

  @override
  Future<List<crdt_api.ServerFfi>> crateApiCrdtGetJoinedServers() =>
      server.crateApiCrdtGetJoinedServers();

  @override
  Future<List<String>> crateApiAgeGateAgeHiddenServers() =>
      server.crateApiAgeGateAgeHiddenServers();

  @override
  Future<void> crateApiAgeGateSetShowNsfwChannels({required bool on_}) =>
      server.crateApiAgeGateSetShowNsfwChannels(on_: on_);

  @override
  Future<String> crateApiCrdtGetChannelLayout({required String serverId}) =>
      server.crateApiCrdtGetChannelLayout(serverId: serverId);

  @override
  Future<void> crateApiCrdtUpdateChannelLayout(
          {required String serverId, required String layoutJson}) =>
      server.crateApiCrdtUpdateChannelLayout(
          serverId: serverId, layoutJson: layoutJson);

  @override
  Future<List<SettingEntry>> crateApiStorageLoadSettingsWithPrefix(
          {required String prefix}) =>
      server.crateApiStorageLoadSettingsWithPrefix(prefix: prefix);

  @override
  Future<List<UnreadMentionCount>>
      crateApiStorageCountUnreadChannelsWithMentions(
              {required String serverId,
              required String localMaster,
              required List<ChannelSeen> channels}) =>
          server.crateApiStorageCountUnreadChannelsWithMentions(
              serverId: serverId,
              localMaster: localMaster,
              channels: channels);

  @override
  Future<void> crateApiCrdtSetChannelVisibility(
          {required String serverId,
          required String channelId,
          required String visibility}) =>
      server.crateApiCrdtSetChannelVisibility(
          serverId: serverId, channelId: channelId, visibility: visibility);

  @override
  Future<void> crateApiCrdtSetChannelPosting(
          {required String serverId,
          required String channelId,
          required String posting}) =>
      server.crateApiCrdtSetChannelPosting(
          serverId: serverId, channelId: channelId, posting: posting);

  @override
  Future<void> crateApiCrdtSetChannelVisibilityLabels(
          {required String serverId,
          required String channelId,
          required List<String> labels}) =>
      server.crateApiCrdtSetChannelVisibilityLabels(
          serverId: serverId, channelId: channelId, labels: labels);

  @override
  Future<void> crateApiCrdtSetChannelPostingLabels(
          {required String serverId,
          required String channelId,
          required List<String> labels}) =>
      server.crateApiCrdtSetChannelPostingLabels(
          serverId: serverId, channelId: channelId, labels: labels);

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) =>
      server.crateApiNetworkLogFromDart(message: message);

  @override
  Future<int> crateApiStorageCountChannelMessagesFfi(
          {required String serverId, required String channelId}) async =>
      1;

  @override
  Future<void> crateApiStorageSaveSetting(
          {required String key, required String value}) async {}

  // What a phone's banner asks before it posts.
  @override
  Future<bool> crateApiStorageHasIdentity() =>
      server.crateApiStorageHasIdentity();

  @override
  Future<bool> crateApiStorageHasPendingWipe() =>
      server.crateApiStorageHasPendingWipe();

  @override
  Future<ProtectionStatus> crateApiIdentityGetIdentityProtectionStatus() =>
      server.crateApiIdentityGetIdentityProtectionStatus();

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => testServers;
}

/// A gaming server: two opt-in channels, one opt-in posting gate, a staff
/// channel and a plain cosmetic label.
OptinServer optinServer({String role = 'member'}) {
  final s = OptinServer(role: role);
  for (final l in [
    optinLabel('games', 'Games', '#22C55E'),
    optinLabel('memes', 'Memes', '#EC4899'),
    optinLabel('art', 'Artist', '#F97316'),
    optinLabel('owl', 'Night owl', '#3B82F6'),
    optinLabel('staff', 'Staff', '#EF4444', access: true),
  ]) {
    s.labels[l.labelId] = l;
  }
  s
    ..channel('general', 'general')
    ..channel('games', 'games', see: ['games'])
    ..channel('raids', 'raid-planning', see: ['games', 'staff'])
    ..channel('memes', 'memes', see: ['memes'])
    ..channel('gallery', 'gallery', post: ['art'])
    ..channel('mods', 'mod-room', see: ['staff'], post: ['owl']);
  return s;
}

List<Override> optinOverrides(OptinServer server) => hollowTestOverrides(extra: [
      serverListProvider.overrideWith(_Servers.new),
      channelListProvider.overrideWith(ChannelListNotifier.new),
      myPermissionsProvider(kServerId1).overrideWith((_) async =>
          server.role == 'member'
              ? Permission.sendMessages | Permission.readMessages
              : Permission.all),
      myRoleProvider(kServerId1).overrideWith((_) async => server.role),
      serverSettingProvider.overrideWith((ref, a) async => ''),
      mutedMembersProvider(kServerId1)
          .overrideWith((_) async => const <crdt_api.MutedMemberFfi>[]),
      bannedMembersProvider(kServerId1).overrideWith((_) async => const []),
      channelGrantsProvider.overrideWith((ref, a) async => const []),
    ]);

/// Opens [page] of the server's settings: the desktop place, or the phone's
/// pushed page. Returns the container, for [optinUpdated].
Future<ProviderContainer> pumpOptinPage(
  WidgetTester tester,
  OptinServer server,
  ServerSettingsPage page, {
  bool phone = false,
  Size? size,
  ThemeData? theme,
  double textScale = 1,
  Key? boundary,
  List<Override> extra = const [],
}) async {
  OptinApi.use(server);
  tester.view.physicalSize =
      size ?? (phone ? const Size(375, 812) : const Size(1280, 860));
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);
  final container = ProviderContainer(overrides: [...optinOverrides(server), ...extra]);
  addTearDown(container.dispose);
  // As the event provider stores a node error.
  server.onError = (message) => container.read(nodeProvider.notifier).state =
      container.read(nodeProvider).copyWith(error: message);
  if (!phone) {
    container.read(selectedServerProvider.notifier).state = kServerId1;
    await container.read(channelListProvider.notifier).loadForServer(kServerId1);
    openServerSettings(container.read, kServerId1, page: page);
  }
  await tester.pumpWidget(RepaintBoundary(
    key: boundary,
    child: UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        debugShowCheckedModeBanner: false,
        theme: theme ?? HollowThemeData.dark(),
        builder: (context, child) => MediaQuery(
          data: MediaQuery.of(context)
              .copyWith(textScaler: TextScaler.linear(textScale)),
          child: child!,
        ),
        home: phone
            ? Consumer(
                builder: (context, ref, _) => Scaffold(
                  body: Center(
                    child: TextButton(
                      onPressed: () =>
                          const MobileServerSettingsRoute(serverId: kServerId1)
                              .openPage(context, ref, page),
                      child: const Text('open'),
                    ),
                  ),
                ),
              )
            : const Scaffold(body: ServerSettingsPlace()),
      ),
    ),
  ));
  if (phone) await tester.tap(find.text('open'));
  await settle(tester);
  return container;
}

/// Frames for loads and transitions; pumpAndSettle would wait on spinners.
Future<void> settle(WidgetTester tester) async {
  for (var i = 0; i < 6; i++) {
    await tester.pump(const Duration(milliseconds: 120));
  }
}

/// What a ServerUpdated event refreshes.
Future<void> optinUpdated(WidgetTester tester, ProviderContainer c) async {
  c.invalidate(serverMembersProvider(kServerId1));
  c.invalidate(serverLabelsProvider(kServerId1));
  c.invalidate(serverChannelsProvider(kServerId1));
  if (c.read(selectedServerProvider) == kServerId1) {
    await c.read(channelListProvider.notifier).loadForServer(kServerId1);
  }
  await settle(tester);
}
