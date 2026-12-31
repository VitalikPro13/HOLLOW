import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/core/services/app_lock_service.dart';
import 'package:hollow/src/rust/api/identity.dart' as identity_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/chat_pane.dart';
import 'package:hollow/src/ui/chat/message_text_parser.dart' show debugTouchFormOverride;
import 'package:hollow/src/ui/components/hollow_info_button.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';
import 'package:hollow/src/ui/settings/settings_catalog.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_pages.dart';
import 'package:hollow/src/ui/settings/settings_place.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Storage nodes S8 phase 1: mock-ups of every storage node screen for
/// Vitalik to pick from, drawn by the real widgets in their real places:
/// Settings > Storage box, Security > Privacy, the offer in a DM, the node
/// link (placement A in the profile panel, B in the chat header), and the
/// node-backed file cards. Desktop and phone, dark and light.
///
/// Output: $HOLLOW_SHOT_DIR/storage_node_s8, else
/// build/ui_screenshots/storage_node_s8.
final _desktop = TargetPlatformVariant.only(TargetPlatform.windows);
final _phone = TargetPlatformVariant.only(TargetPlatform.android);

const _mayaDevice = 'device_of_maya_123';
const _maya = 'master_of_maya_456';
const _jonas = 'master_of_jonas_789';
const _priya = 'master_of_priya_012';
const _nodeId = '7f3ac1e09b2d48f6a5c3e71d0b9f42a8';
final _now = DateTime(2026, 11, 22, 14, 30);

class _Api implements RustLibApi {
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  /// Every large file is refused: that friend was never offered our node.
  @override
  Future<List<node_api.SendRouteFfi>> crateApiStorageNodeStorageNodeSendRoutes(
          {required String peerId,
          required List<node_api.SendRouteAsk> files}) async =>
      [
        for (final _ in files)
          const node_api.SendRouteFfi(
              own: true, friend: 'refused', why: 'not_offered'),
      ];

  /// Whether the App lock rows of Security land; they stay loading otherwise.
  static bool lockLands = false;

  @override
  Future<identity_api.ProtectionStatus>
      crateApiIdentityGetIdentityProtectionStatus() => lockLands
          ? Future.value(const identity_api.ProtectionStatus(
              isEncrypted: true,
              hasPassword: true,
              hasOsKeychain: false,
              osKeychainAvailable: true))
          : Completer<Never>().future;

  @override
  Future<bool> crateApiIdentityKeychainDefaultEligible() async => true;

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _NoSecrets implements AppLockStore {
  @override
  Future<String?> read(String key) async => null;
  @override
  Future<void> write(String key, String value) async {}
  @override
  Future<void> delete(String key) async {}
  @override
  Future<Map<String, String>> readAll() async => const {};
}

/// Picks one file too big to send without a storage node.
class _BigFilePicker extends FilePicker {
  @override
  Future<FilePickerResult?> pickFiles({
    String? dialogTitle,
    String? initialDirectory,
    FileType type = FileType.any,
    List<String>? allowedExtensions,
    Function(FilePickerStatus)? onFileLoading,
    bool allowCompression = false,
    int compressionQuality = 0,
    bool allowMultiple = false,
    bool withData = false,
    bool withReadStream = false,
    bool lockParentWindow = false,
    bool readSequential = false,
  }) async =>
      FilePickerResult([
        PlatformFile(
            name: 'trailer_cut_v4.zip',
            path: '/tmp/trailer_cut_v4.zip',
            size: 860 * 1024 * 1024),
      ]);
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

class _Links extends DeviceLinkNotifier {
  @override
  DeviceLinkState build() => const DeviceLinkState(links: {_mayaDevice: _maya});
}

storage_api.UserProfile _profile(String id, String name, {String status = ''}) =>
    storage_api.UserProfile(
      peerId: id,
      displayName: name,
      status: status,
      aboutMe: '',
      updatedAt: 1,
      twitchUsername: '',
      showcaseBoard: '',
      avatarFrame: '',
      avatarAnim: '',
      bannerAnim: '',
      supportCreds: '',
      nameColor: '',
      background: '',
    );

class _Profiles extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() => {
        _mayaDevice: _profile(_mayaDevice, 'Maya', status: 'Back on Monday'),
        _maya: _profile(_maya, 'Maya', status: 'Back on Monday'),
        _jonas: _profile(_jonas, 'Jonas'),
        _priya: _profile(_priya, 'Priya'),
        kLocalPeerId: _profile(kLocalPeerId, 'Alex'),
      };
}

class _NoFriends extends FriendsNotifier {
  @override
  Map<String, FriendInfo> build() => const {};
}

class _Friends extends FriendsNotifier {
  @override
  Map<String, FriendInfo> build() => {
        for (final id in [_maya, _jonas, _priya])
          id: FriendInfo(
            peerId: id,
            status: 'accepted',
            direction: '',
            requestedAt: 1,
            updatedAt: 1,
          ),
      };
}

FileAttachment _file(String id, String name, String ext, int mb) =>
    FileAttachment(
      fileId: id,
      fileName: name,
      fileExt: ext,
      mimeType: 'application/octet-stream',
      sizeBytes: mb * 1024 * 1024,
      isImage: false,
      totalChunks: 1,
    );

/// A DM whose files show every node-backed card state.
class _Chat extends ChatNotifier {
  _Chat(this.withFiles);
  final bool withFiles;

  @override
  Map<String, List<ChatMessage>> build() => {
        _mayaDevice: [
          ChatMessage(
            text: 'Leaving for the mountains tomorrow, no signal up there.',
            isMe: false,
            messageId: 'm1',
            timestamp: _now.subtract(const Duration(minutes: 50)),
          ),
          ChatMessage(
            text: 'Send me the edit before you go?',
            isMe: true,
            messageId: 'm2',
            timestamp: _now.subtract(const Duration(minutes: 48)),
          ),
          if (withFiles) ...[
            ChatMessage(
              text: '',
              isMe: false,
              messageId: 'm3',
              timestamp: _now.subtract(const Duration(minutes: 40)),
              fileAttachment: _file('f-friend', 'trailer_cut_v4.zip', 'zip', 860),
            ),
            ChatMessage(
              text: '',
              isMe: false,
              messageId: 'm4',
              timestamp: _now.subtract(const Duration(minutes: 39)),
              fileAttachment: _file('f-wait', 'color_grade.drp', 'drp', 120),
            ),
            ChatMessage(
              text: '',
              isMe: false,
              messageId: 'm5',
              timestamp: _now.subtract(const Duration(minutes: 38)),
              fileAttachment: _file('f-gone', 'old_project.blend', 'blend', 64),
            ),
            ChatMessage(
              text: '',
              isMe: true,
              messageId: 'm6',
              timestamp: _now.subtract(const Duration(minutes: 30)),
              fileAttachment: _file('f-own', 'score_draft.pdf', 'pdf', 3),
            ),
          ] else
            ChatMessage(
              text: 'Here it is, see you next week!',
              isMe: false,
              messageId: 'm3',
              timestamp: _now.subtract(const Duration(minutes: 40)),
            ),
        ],
      };
}

FileTransferState _avail(String id, String state, {String peer = _maya}) =>
    FileTransferState(
      fileId: id,
      fileName: '',
      sizeBytes: 0,
      totalChunks: 1,
      availability: FileAvailabilityState(state: state, peerId: peer),
    );

/// The state the second card shows (S9 shoots the home network one there).
String _secondState = FileAvailabilityState.nodeWaiting;

/// S6's node states, as Rust names them.
class _Transfers extends FileTransferNotifier {
  @override
  Map<String, FileTransferState> build() => {
        'f-friend': _avail('f-friend', FileAvailabilityState.node),
        'f-wait': _avail('f-wait', _secondState),
        'f-gone': _avail('f-gone', FileAvailabilityState.nodeGone),
        'f-own': _avail('f-own', FileAvailabilityState.ownNode,
            peer: kLocalPeerId),
      };
}

const _newNodeId = 'c41d09e7aa3b5f2816e0d7c94b3a1f65';

/// The node id in groups of four, as Rust spells it.
String _fp(String id) => [
      for (var i = 0; i < id.length; i += 4) id.substring(i, i + 4),
    ].join('-');

/// A fresh node at whatever address is typed, unclaimed, under a new key.
class _Actions extends NodeActions {
  _Actions({this.unreachable = false}) : super(onChanged: _none);
  static void _none() {}

  /// The node does not answer its probe.
  final bool unreachable;

  @override
  Future<NodeProbeView> probe(String endpoint) async {
    if (unreachable) throw Exception('The storage box did not answer');
    return NodeProbeView(
        endpoint: 'https://node.vitalii.example/',
        nodeId: _newNodeId,
        fingerprint: _fp(_newNodeId));
  }

  @override
  Future<void> connect(String endpoint, String nodeId, String token) async {}
}

OwnNodeView _own(OwnNodeHealth health, {bool home = false}) => OwnNodeView(
      endpoint: 'https://node.vitalii.example',
      nodeId: _nodeId,
      fingerprint: _fp(_nodeId),
      health: health,
      // The page reads the real clock.
      checkedAt: health == OwnNodeHealth.notAnswering
          ? DateTime.now().subtract(const Duration(minutes: 25))
          : DateTime.now().subtract(const Duration(minutes: 2)),
      usedBytes: health == OwnNodeHealth.full
          ? 499 * 1024 * 1024 * 1024
          : 12 * 1024 * 1024 * 1024 + 400 * 1024 * 1024,
      quotaBytes: 500 * 1024 * 1024 * 1024,
      maxFileBytes: 4 * 1024 * 1024 * 1024,
      friendsUsing: const [_maya, _jonas],
      homeNetwork: home,
    );

const _healthy = NodeLinkView(
  weOffer: true,
  theyAccepted: true,
  theyOffer: true,
  weAccepted: true,
  theirOwnerOk: true,
  theirFriendOk: true,
  ourNodeOk: true,
  weReachTheirs: true,
  ourHost: 'node.vitalii.example',
  theirHost: 'files.maya.example',
);

const _troubled = NodeLinkView(
  weOffer: true,
  theyAccepted: true,
  theyOffer: true,
  weAccepted: true,
  theirOwnerOk: true,
  theirFriendOk: false,
  ourNodeOk: true,
  weReachTheirs: null,
  ourHost: 'node.vitalii.example',
  theirHost: 'files.maya.example',
);

const _offered = NodeLinkView(
  weOffer: true,
  theyAccepted: true,
  theyOffer: true,
  theirFriendOk: true,
  ourNodeOk: true,
  ourHost: 'node.vitalii.example',
  theirHost: 'files.maya.example',
);

/// Maya offers her node and we have not answered: the panel's row answers it.
const _offerUnanswered =
    NodeLinkView(theyOffer: true, theirHost: 'files.maya.example');

const _pending = NodeLinkView(
  weOffer: true,
  theyAccepted: null,
  theyOffer: true,
  weAccepted: false,
  ourHost: 'node.vitalii.example',
  theirHost: 'files.maya.example',
);

List<Override> _nodeOverrides({
  OwnNodeView? own,
  NodeSharingView sharing = const NodeSharingView(),
  NodeLinkView? link,
  NodeOfferView? offer,
  bool foreign = false,
  bool files = false,
  bool readFailed = false,
  bool unreachable = false,
  bool noFriends = false,
}) =>
    hollowTestOverrides(extra: [
      deviceLinkProvider.overrideWith(_Links.new),
      connectionStatusProvider.overrideWith(TestRelayStatus.new),
      profileProvider.overrideWith(_Profiles.new),
      friendsProvider
          .overrideWith(noFriends ? _NoFriends.new : _Friends.new),
      chatProvider.overrideWith(() => _Chat(files)),
      fileTransferProvider.overrideWith(_Transfers.new),
      ownNodeViewProvider.overrideWithValue(own),
      ownNodeReadFailedProvider.overrideWithValue(readFailed),
      nodeSharingProvider.overrideWithValue(sharing),
      nodeLinkViewProvider.overrideWith((_, m) => m == _maya ? link : null),
      nodeOfferViewProvider.overrideWith((_, m) => m == _maya ? offer : null),
      nodeForeignOfferProvider.overrideWith((_, m) => m == _maya && foreign),
      nodeActionsProvider
          .overrideWithValue(_Actions(unreachable: unreachable)),
    ]);

/// The "i" of the setting named [title].
Finder _infoOf(String title) => find.byWidgetPredicate(
    (w) => w is HollowInfoButton && w.setting == title);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}/build/ui_screenshots'}/storage_node_s8';

  setUpAll(() async {
    RustLib.initMock(api: _Api());
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
    final lucide = await rootBundle.load(
      'packages/lucide_icons_flutter/assets/lucide.ttf',
    );
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    final families = <String, List<ByteData>>{};
    for (final face in Directory('assets/fonts').listSync()) {
      final name = face.uri.pathSegments.last;
      if (!name.endsWith('.ttf')) continue;
      final family = name.startsWith('Onest')
          ? 'Onest'
          : name.startsWith('GeistMono')
              ? 'GeistMono'
              : null;
      if (family == null) continue;
      final bytes = File(face.path).readAsBytesSync();
      families.putIfAbsent(family, () => []).add(ByteData.view(bytes.buffer));
    }
    for (final e in families.entries) {
      final loader = FontLoader(e.key);
      for (final b in e.value) {
        loader.addFont(Future.value(b));
      }
      await loader.load();
    }
  });

  Future<void> capture(WidgetTester tester, String name) async {
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final file = File('$outDir/$name.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data.buffer.asUint8List());
      debugPrint('[screenshot] wrote ${file.path}');
    });
  }

  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 6; i++) {
      await tester.pump(const Duration(milliseconds: 100));
    }
  }

  /// The test's container: [finish] disposes it, so the app's periodic
  /// provider timers end with the test.
  ProviderContainer? live;

  /// Unmounts and outlives every timer the surfaces start.
  Future<void> finish(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox());
    live?.dispose();
    live = null;
    await tester.pump(const Duration(minutes: 2));
  }

  Future<ProviderContainer> pump(
    WidgetTester tester, {
    required Size size,
    required Widget home,
    required List<Override> overrides,
    bool light = false,
    GlobalKey<NavigatorState>? nav,
  }) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    // A phone shot draws what a phone draws: touch text and targets, and no
    // desktop-only rows (the variant alone cannot reach `Platform`).
    debugTouchFormOverride = defaultTargetPlatform == TargetPlatform.android ||
        defaultTargetPlatform == TargetPlatform.iOS;
    addTearDown(() => debugTouchFormOverride = null);
    final container = live = ProviderContainer(overrides: overrides);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          navigatorKey: nav,
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          home: home,
        ),
      ),
    ));
    await settle(tester);
    return container;
  }

  const desk = Size(1280, 860);
  const phone = Size(390, 844);
  const settingsPlace = Scaffold(body: SettingsPlace());
  String theme(bool light) => light ? 'light' : 'dark';

  Widget phonePage(SettingsCategory c) => MobileSettingsSubPage(
        title: c.label,
        child: SettingsDensity(
          touch: true,
          child: SingleChildScrollView(
            padding: const EdgeInsets.fromLTRB(HollowSpacing.lg,
                HollowSpacing.sm, HollowSpacing.lg, HollowSpacing.xl),
            child: settingsPageFor(c),
          ),
        ),
      );

  Future<void> desktopSettings(WidgetTester t, SettingsCategory c,
      {required List<Override> overrides, bool light = false, Size size = desk}) async {
    final container = live = ProviderContainer(overrides: overrides);
    openSettings(container.read, category: c);
    t.view.physicalSize = size;
    t.view.devicePixelRatio = 1.0;
    addTearDown(t.view.reset);
    await t.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          home: settingsPlace,
        ),
      ),
    ));
    await settle(t);
  }

  // -- 1. Settings > Storage box --

  for (final light in [false, true]) {
    testWidgets('settings desktop, no node, ${theme(light)}', (t) async {
      await desktopSettings(t, SettingsCategory.storageNode,
          overrides: _nodeOverrides(), light: light);
      await capture(t, 'settings_desktop_none_${theme(light)}');
      await finish(t);
    }, variant: _desktop);

    testWidgets('settings desktop, working, ${theme(light)}', (t) async {
      await desktopSettings(t, SettingsCategory.storageNode,
          overrides: _nodeOverrides(own: _own(OwnNodeHealth.ok)), light: light);
      await capture(t, 'settings_desktop_ok_${theme(light)}');
      await finish(t);
    }, variant: _desktop);

    testWidgets('settings desktop, fingerprint step, ${theme(light)}',
        (t) async {
      await desktopSettings(t, SettingsCategory.storageNode,
          overrides: _nodeOverrides(), light: light);
      await t.tap(find.text(kNodeConnect));
      await settle(t);
      await t.enterText(find.byType(TextField).at(1), 'node.vitalii.example');
      await settle(t);
      if (!light) await capture(t, 'settings_desktop_connect_dialog_dark');
      await t.tap(find.text(kNodeNext));
      await settle(t);
      await t.enterText(find.byType(TextField).at(1), '9c41e7d2' * 8);
      await settle(t);
      await capture(t, 'settings_desktop_fingerprint_${theme(light)}');
      await finish(t);
    }, variant: _desktop);

    testWidgets('settings phone, working, ${theme(light)}', (t) async {
      await pump(t,
          size: phone,
          light: light,
          home: phonePage(SettingsCategory.storageNode),
          overrides: _nodeOverrides(own: _own(OwnNodeHealth.ok)));
      await capture(t, 'settings_phone_ok_${theme(light)}');
      await finish(t);
    }, variant: _phone);
  }

  for (final (h, name) in [
    (OwnNodeHealth.notAnswering, 'notanswering'),
    (OwnNodeHealth.full, 'full'),
    (OwnNodeHealth.keyChanged, 'keychanged'),
  ]) {
    testWidgets('settings desktop, $name', (t) async {
      await desktopSettings(t, SettingsCategory.storageNode,
          overrides: _nodeOverrides(own: _own(h)));
      await capture(t, 'settings_desktop_${name}_dark');
      if (h == OwnNodeHealth.keyChanged) {
        await t.tap(find.text(kNodeCheckKey));
        await settle(t);
        await capture(t, 'settings_desktop_keychanged_dialog_dark');
      }
      await finish(t);
    }, variant: _desktop);
  }

  testWidgets('settings desktop, 800 wide', (t) async {
    await desktopSettings(t, SettingsCategory.storageNode,
        overrides: _nodeOverrides(own: _own(OwnNodeHealth.notAnswering)),
        size: const Size(800, 860));
    await capture(t, 'settings_desktop_800_dark');
    await finish(t);
  }, variant: _desktop);

  testWidgets('settings phone, no node', (t) async {
    await pump(t,
        size: phone,
        home: phonePage(SettingsCategory.storageNode),
        overrides: _nodeOverrides());
    await capture(t, 'settings_phone_none_dark');
    await finish(t);
  }, variant: _phone);

  testWidgets('settings phone, 320 wide, key changed', (t) async {
    await pump(t,
        size: const Size(320, 700),
        home: phonePage(SettingsCategory.storageNode),
        overrides: _nodeOverrides(own: _own(OwnNodeHealth.keyChanged)));
    await capture(t, 'settings_phone_320_keychanged_dark');
    await finish(t);
  }, variant: _phone);

  // -- 2. Security > Privacy --

  const picked = NodeSharingView(
      mode: 'picked', picks: [_maya, _jonas], offerDefault: 'ask');

  Future<void> toPrivacy(WidgetTester t) async {
    await t.ensureVisible(find.text('Privacy'));
    await settle(t);
  }

  for (final light in [false, true]) {
    testWidgets('privacy desktop, ${theme(light)}', (t) async {
      await desktopSettings(t, SettingsCategory.security,
          overrides: _nodeOverrides(
              own: _own(OwnNodeHealth.ok), sharing: picked),
          light: light);
      await toPrivacy(t);
      await capture(t, 'privacy_desktop_${theme(light)}');
      await t.tap(_infoOf(kNodeWhoTitle));
      await settle(t);
      expect(find.text(kNodeWhoInfo), findsOneWidget);
      await capture(t, 'privacy_desktop_info_${theme(light)}');
      await finish(t);
    }, variant: _desktop);

    testWidgets('privacy phone, ${theme(light)}', (t) async {
      await pump(t,
          size: phone,
          light: light,
          home: phonePage(SettingsCategory.security),
          overrides: _nodeOverrides(
              own: _own(OwnNodeHealth.ok),
              sharing: const NodeSharingView(
                  mode: 'all', leftOut: [_jonas], offerDefault: 'always')));
      await toPrivacy(t);
      await capture(t, 'privacy_phone_${theme(light)}');
      await t.tap(_infoOf(kNodeOffersTitle));
      await settle(t);
      expect(find.text(kNodeOffersInfo), findsOneWidget);
      await capture(t, 'privacy_phone_info_${theme(light)}');
      await finish(t);
    }, variant: _phone);
  }

  testWidgets('privacy desktop, no node, never', (t) async {
    await desktopSettings(t, SettingsCategory.security,
        overrides: _nodeOverrides(
            sharing: const NodeSharingView(offerDefault: 'never')));
    await toPrivacy(t);
    await capture(t, 'privacy_desktop_nonode_dark');
    await finish(t);
  }, variant: _desktop);

  testWidgets('privacy desktop, pick dialog', (t) async {
    await desktopSettings(t, SettingsCategory.security,
        overrides: _nodeOverrides(own: _own(OwnNodeHealth.ok), sharing: picked));
    await toPrivacy(t);
    await t.tap(find.text(kNodeChoose));
    await settle(t);
    await capture(t, 'privacy_desktop_pick_dialog_dark');
    await finish(t);
  }, variant: _desktop);

  const allButJonas =
      NodeSharingView(mode: 'all', leftOut: [_jonas], offerDefault: 'ask');

  testWidgets('privacy desktop, all friends but one', (t) async {
    await desktopSettings(t, SettingsCategory.security,
        overrides:
            _nodeOverrides(own: _own(OwnNodeHealth.ok), sharing: allButJonas));
    await toPrivacy(t);
    await capture(t, 'privacy_desktop_leftout_dark');
    await t.tap(find.text(kNodeChoose));
    await settle(t);
    await capture(t, 'privacy_desktop_leftout_dialog_dark');
    await finish(t);
  }, variant: _desktop);

  testWidgets('privacy desktop, pick dialog, no friends', (t) async {
    await desktopSettings(t, SettingsCategory.security,
        overrides: _nodeOverrides(
            own: _own(OwnNodeHealth.ok), sharing: picked, noFriends: true));
    await toPrivacy(t);
    await t.tap(find.text(kNodeChoose));
    await settle(t);
    await capture(t, 'privacy_desktop_pick_dialog_empty_dark');
    await finish(t);
  }, variant: _desktop);

  testWidgets('settings desktop, read failed', (t) async {
    await desktopSettings(t, SettingsCategory.storageNode,
        overrides: _nodeOverrides(readFailed: true));
    await capture(t, 'settings_desktop_readfailed_dark');
    await finish(t);
  }, variant: _desktop);

  testWidgets('settings phone, read failed', (t) async {
    await pump(t,
        size: phone,
        home: phonePage(SettingsCategory.storageNode),
        overrides: _nodeOverrides(readFailed: true));
    await capture(t, 'settings_phone_readfailed_dark');
    await finish(t);
  }, variant: _phone);

  testWidgets('settings desktop, key changed, node unreachable', (t) async {
    await desktopSettings(t, SettingsCategory.storageNode,
        overrides: _nodeOverrides(
            own: _own(OwnNodeHealth.keyChanged), unreachable: true));
    await t.tap(find.text(kNodeCheckKey));
    await settle(t);
    await capture(t, 'settings_desktop_keychanged_unreachable_dark');
    await finish(t);
  }, variant: _desktop);

  // -- 3. The offer, and the foreign-offer alert --

  Future<void> dmDesktop(WidgetTester t,
      {required List<Override> overrides,
      bool light = false,
      bool panel = true,
      Size size = desk}) async {
    final c = await pump(t,
        size: size,
        light: light,
        // Settings covers the chat, as in the shell.
        home: Scaffold(
          body: Consumer(
            builder: (_, ref, _) => ref.watch(settingsTabOpenProvider)
                ? const SettingsPlace()
                : const ChatPane(peerId: _mayaDevice),
          ),
        ),
        overrides: overrides);
    c.read(dmProfilePanelProvider.notifier).state = panel;
    await settle(t);
  }

  Future<GlobalKey<NavigatorState>> dmPhone(WidgetTester t,
      {required List<Override> overrides,
      bool light = false,
      Size size = phone}) async {
    final nav = GlobalKey<NavigatorState>();
    await pump(t,
        size: size,
        light: light,
        nav: nav,
        home: const Scaffold(body: SizedBox()),
        overrides: overrides);
    unawaited(nav.currentState!.push(hollowMobileRoute<void>(
      settings: const RouteSettings(name: MobileChatRoute.routeName),
      builder: (_) => const MobileChatRoute(peerId: _mayaDevice),
    )));
    await t.pump();
    await t.pump(const Duration(milliseconds: 400));
    await settle(t);
    return nav;
  }

  final offer = NodeOfferView(
      owner: _maya,
      host: 'files.maya.example',
      at: _now.subtract(const Duration(minutes: 20)));

  for (final light in [false, true]) {
    testWidgets('offer desktop, ${theme(light)}', (t) async {
      await dmDesktop(t,
          light: light,
          overrides: _nodeOverrides(offer: offer, link: _offerUnanswered));
      await capture(t, 'offer_desktop_${theme(light)}');
      await finish(t);
    }, variant: _desktop);

    testWidgets('offer phone, ${theme(light)}', (t) async {
      await dmPhone(t,
          light: light,
          overrides: _nodeOverrides(offer: offer, link: _offerUnanswered));
      await capture(t, 'offer_phone_${theme(light)}');
      await finish(t);
    }, variant: _phone);
  }

  testWidgets('offer desktop, answered', (t) async {
    await dmDesktop(t,
        overrides: _nodeOverrides(
            offer: NodeOfferView(
                owner: _maya,
                host: 'files.maya.example',
                state: 'accepted',
                at: offer.at),
            link: const NodeLinkView(
                theyOffer: true,
                weAccepted: true,
                theirHost: 'files.maya.example')));
    await capture(t, 'offer_desktop_answered_dark');
    await finish(t);
  }, variant: _desktop);

  for (final light in [false, true]) {
    testWidgets('warning dot desktop, panel closed, ${theme(light)}',
        (t) async {
      await dmDesktop(t,
          light: light, panel: false, overrides: _nodeOverrides(link: _troubled));
      await capture(t, 'dot_desktop_${theme(light)}');
      await finish(t);
    }, variant: _desktop);

    testWidgets('warning dot phone header, ${theme(light)}', (t) async {
      await dmPhone(t, light: light, overrides: _nodeOverrides(link: _troubled));
      await capture(t, 'dot_phone_${theme(light)}');
      await finish(t);
    }, variant: _phone);
  }

  // Before|after pairs: with no node data every new surface draws nothing,
  // which is the DM as it was before S8.
  testWidgets('before|after, DM desktop', (t) async {
    await dmDesktop(t, overrides: _nodeOverrides());
    await capture(t, 'pair_dm_desktop_before');
    await finish(t);
    await dmDesktop(t, overrides: _nodeOverrides(link: _offered, offer: offer));
    await capture(t, 'pair_dm_desktop_after');
    await finish(t);
  }, variant: _desktop);

  testWidgets('before|after, phone header and profile sheet', (t) async {
    await dmPhone(t, overrides: _nodeOverrides());
    await capture(t, 'pair_phone_header_before');
    await t.tap(find.bySemanticsLabel(RegExp('^Profile of Maya')));
    await settle(t);
    await capture(t, 'pair_phone_sheet_before');
    await finish(t);
    await dmPhone(t, overrides: _nodeOverrides(link: _troubled));
    await capture(t, 'pair_phone_header_after');
    await t.tap(find.bySemanticsLabel(RegExp('^Profile of Maya')));
    await settle(t);
    await capture(t, 'pair_phone_sheet_after');
    await finish(t);
  }, variant: _phone);

  testWidgets('foreign offer alert desktop', (t) async {
    await dmDesktop(t, overrides: _nodeOverrides(foreign: true));
    await capture(t, 'foreign_desktop_dark');
    await finish(t);
  }, variant: _desktop);

  testWidgets('foreign offer alert phone', (t) async {
    await dmPhone(t, light: true, overrides: _nodeOverrides(foreign: true));
    await capture(t, 'foreign_phone_light');
    await finish(t);
  }, variant: _phone);

  // -- 4. The node link in the profile panel (phone: the profile sheet) --

  for (final light in [false, true]) {
    testWidgets('link A desktop, healthy, ${theme(light)}', (t) async {
      await dmDesktop(t, light: light, overrides: _nodeOverrides(link: _healthy));
      await capture(t, 'linkA_desktop_healthy_${theme(light)}');
      await finish(t);
    }, variant: _desktop);

    testWidgets('link A phone, ${theme(light)}', (t) async {
      await dmPhone(t, light: light, overrides: _nodeOverrides(link: _troubled));
      await t.tap(find.bySemanticsLabel(RegExp('^Profile of Maya')));
      await settle(t);
      await capture(t, 'linkA_phone_${theme(light)}');
      await finish(t);
    }, variant: _phone);
  }

  for (final (v, name) in [(_troubled, 'troubled'), (_pending, 'pending')]) {
    testWidgets('link A desktop, $name', (t) async {
      await dmDesktop(t, overrides: _nodeOverrides(link: v));
      await capture(t, 'linkA_desktop_${name}_dark');
      await finish(t);
    }, variant: _desktop);
  }

  // -- 5. Node-backed file cards --

  for (final light in [false, true]) {
    testWidgets('files desktop, ${theme(light)}', (t) async {
      await dmDesktop(t,
          light: light, panel: false, overrides: _nodeOverrides(files: true));
      await capture(t, 'files_desktop_${theme(light)}');
      await finish(t);
    }, variant: _desktop);

    testWidgets('files phone, ${theme(light)}', (t) async {
      await dmPhone(t, light: light, overrides: _nodeOverrides(files: true));
      await capture(t, 'files_phone_${theme(light)}');
      await finish(t);
    }, variant: _phone);
  }

  // -- S9 BUG B: a node whose address leads into the owner's home network --

  const homeLink = NodeLinkView(
    theyOffer: true,
    weAccepted: true,
    theirOwnerOk: true,
    weReachTheirs: false,
    theirNodeHome: true,
    theirHost: 'files.maya.example',
  );

  for (final light in [false, true]) {
    testWidgets('s9 home card and link desktop, ${theme(light)}', (t) async {
      _secondState = FileAvailabilityState.nodeHome;
      addTearDown(() => _secondState = FileAvailabilityState.nodeWaiting);
      await dmDesktop(t,
          light: light,
          overrides: _nodeOverrides(files: true, link: homeLink));
      await capture(t, 's9_home_card_desktop_${theme(light)}');
      await finish(t);
    }, variant: _desktop);

    testWidgets('s9 home card phone, ${theme(light)}', (t) async {
      _secondState = FileAvailabilityState.nodeHome;
      addTearDown(() => _secondState = FileAvailabilityState.nodeWaiting);
      await dmPhone(t,
          light: light, overrides: _nodeOverrides(files: true, link: homeLink));
      await capture(t, 's9_home_card_phone_${theme(light)}');
      await t.tap(find.bySemanticsLabel(RegExp('^Profile of Maya')));
      await settle(t);
      await capture(t, 's9_home_link_phone_${theme(light)}');
      await finish(t);
    }, variant: _phone);

    testWidgets('s9 home warning settings desktop, ${theme(light)}', (t) async {
      await desktopSettings(t, SettingsCategory.storageNode,
          overrides: _nodeOverrides(
              own: _own(OwnNodeHealth.ok, home: true),
              sharing: const NodeSharingView(mode: 'all')),
          light: light);
      await capture(t, 's9_home_settings_desktop_${theme(light)}');
      await finish(t);
    }, variant: _desktop);

    testWidgets('s9 home warning settings phone, ${theme(light)}', (t) async {
      await pump(t,
          size: phone,
          light: light,
          home: phonePage(SettingsCategory.storageNode),
          overrides: _nodeOverrides(
              own: _own(OwnNodeHealth.ok, home: true),
              sharing: const NodeSharingView(mode: 'all')));
      await capture(t, 's9_home_settings_phone_${theme(light)}');
      await finish(t);
    }, variant: _phone);
  }

  testWidgets('s9 home settings phone, 320 wide', (t) async {
    await pump(t,
        size: const Size(320, 700),
        home: phonePage(SettingsCategory.storageNode),
        overrides: _nodeOverrides(
              own: _own(OwnNodeHealth.ok, home: true),
              sharing: const NodeSharingView(mode: 'all')));
    await capture(t, 's9_home_settings_phone320_dark');
    await finish(t);
  }, variant: _phone);

  // -- S9 FINDING C: Offer for a friend our node is not offered to --

  final leftOut = _nodeOverrides(
      own: _own(OwnNodeHealth.ok),
      sharing: const NodeSharingView(mode: 'all', leftOut: [_maya]),
      link: const NodeLinkView(ourHost: 'node.vitalii.example'));

  void toast(WidgetTester t) => HollowToast.show(
        t.element(find.byType(Scaffold).first),
        largeFileRefusedNotice(
            fileName: 'trailer_cut_v4.zip', why: 'not_offered', friendName: 'Maya'),
        duration: const Duration(seconds: 30),
        actionLabel: kNodeOfferAction,
        onAction: () {},
      );

  // Nobody may use our node: the toast points to the setting and opens it, and
  // the profile says nothing. The toast comes from the real composer, so both
  // composers are shown to say it.
  Future<void> attachBigFile(WidgetTester t, {bool phone = false}) async {
    FilePicker.platform = _BigFilePicker();
    await t.tap(find.bySemanticsLabel('Attach a file').first);
    await settle(t);
    if (phone) {
      await t.tap(find.text('File'));
      await settle(t);
    }
    expect(find.textContaining('use your storage box in Security'),
        findsOneWidget);
    expect(find.text(kNodeOfferAction), findsNothing);
    expect(find.text(kNodeOpenSettings), findsOneWidget);
  }

  /// Security with its App lock rows landed: [toast] presses the toast's
  /// button; without it the page opens as from anywhere else, at its top.
  Future<void> landInSecurity(WidgetTester t,
      {required bool toast, GlobalKey<NavigatorState>? nav}) async {
    _Api.lockLands = true;
    // Fresh per test: its first read stays in that test's clock.
    AppLockService.debugReplace(
        store: _NoSecrets(),
        profileId: (_) => 'p',
        opensIdentity: (_) async => false);
    addTearDown(() => _Api.lockLands = false);
    if (toast) {
      await t.tap(find.text(kNodeOpenSettings));
    } else if (nav != null) {
      openMobileSettingsPage(
          nav.currentContext!, SettingsCategory.security);
    } else {
      openSettings(live!.read, category: SettingsCategory.security);
    }
    await settle(t);
  }

  final nobody = _nodeOverrides(
      own: _own(OwnNodeHealth.ok),
      link: const NodeLinkView(ourHost: 'node.vitalii.example'));

  for (final light in [false, true]) {
    testWidgets('s9 nobody desktop, ${theme(light)}', (t) async {
      const size = Size(1280, 720);
      await dmDesktop(t, light: light, overrides: nobody);
      expect(find.text(kNodeYourNode), findsNothing);
      await capture(t, 's9_nobody_profile_desktop_${theme(light)}');
      await attachBigFile(t);
      await capture(t, 's9_nobody_toast_desktop_${theme(light)}');
      t.view.physicalSize = size;
      await landInSecurity(t, toast: true);
      await capture(t, 's9_nobody_landing_desktop_${theme(light)}');
      await finish(t);
      await dmDesktop(t, light: light, size: size, overrides: nobody);
      await landInSecurity(t, toast: false);
      await capture(t, 'before_s9_nobody_landing_desktop_${theme(light)}');
      await finish(t);
    }, variant: _desktop);

    for (final (size, name) in const [
      (Size(390, 844), 'phone'),
      (Size(320, 568), 'phone320'),
    ]) {
      testWidgets('s9 nobody $name, ${theme(light)}', (t) async {
        await dmPhone(t, light: light, size: size, overrides: nobody);
        await attachBigFile(t, phone: true);
        await capture(t, 's9_nobody_toast_${name}_${theme(light)}');
        await landInSecurity(t, toast: true);
        await capture(t, 's9_nobody_landing_${name}_${theme(light)}');
        await finish(t);
        final nav =
            await dmPhone(t, light: light, size: size, overrides: nobody);
        await landInSecurity(t, toast: false, nav: nav);
        await capture(t, 'before_s9_nobody_landing_${name}_${theme(light)}');
        await finish(t);
      }, variant: _phone);
    }

    testWidgets('s9 nobody profile phone, ${theme(light)}', (t) async {
      await dmPhone(t, light: light, overrides: nobody);
      await t.tap(find.bySemanticsLabel(RegExp('^Profile of Maya')));
      await settle(t);
      expect(find.text(kNodeYourNode), findsNothing);
      await capture(t, 's9_nobody_profile_phone_${theme(light)}');
      await finish(t);
    }, variant: _phone);
  }

  for (final light in [false, true]) {
    testWidgets('s9 offer row and toast desktop, ${theme(light)}', (t) async {
      await dmDesktop(t, light: light, overrides: leftOut);
      await capture(t, 's9_offer_row_desktop_${theme(light)}');
      toast(t);
      await settle(t);
      await capture(t, 's9_offer_toast_desktop_${theme(light)}');
      HollowToast.dismissCurrent();
      await finish(t);
    }, variant: _desktop);

    testWidgets('s9 offer row and toast phone, ${theme(light)}', (t) async {
      await dmPhone(t, light: light, overrides: leftOut);
      toast(t);
      await settle(t);
      await capture(t, 's9_offer_toast_phone_${theme(light)}');
      HollowToast.dismissCurrent();
      await t.tap(find.bySemanticsLabel(RegExp('^Profile of Maya')));
      await settle(t);
      await capture(t, 's9_offer_row_phone_${theme(light)}');
      await finish(t);
    }, variant: _phone);
  }
}
