/// Every surface whose corners the shape settings (#186) move, and what they
/// draw. It names nothing of the feature, so it also runs on code from before
/// it: `test/fixtures/corner_pins.json` was written that way.
library;

import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/models/strip_item.dart';
import 'package:hollow/src/core/providers/avatar_provider.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/server_avatar_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/ui/call/call_person_tile.dart';
import 'package:hollow/src/ui/call/call_stage_data.dart';
import 'package:hollow/src/ui/chat/album_bubble.dart';
import 'package:hollow/src/ui/chat/dm_profile_panel.dart';
import 'package:hollow/src/ui/chat/emote_image.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';
import 'package:hollow/src/ui/chat/hollow_link_card.dart';
import 'package:hollow/src/ui/chat/hollow_link_utils.dart';
import 'package:hollow/src/ui/chat/link_preview_card.dart';
import 'package:hollow/src/ui/chat/staged_attachments.dart';
import 'package:hollow/src/ui/chat/staged_link_preview_card.dart';
import 'package:hollow/src/ui/components/avatar_frame.dart';
import 'package:hollow/src/ui/components/conversation_row.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_focus_ring.dart';
import 'package:hollow/src/ui/components/hollow_skeleton.dart';
import 'package:hollow/src/ui/components/profile_identity_column.dart';
import 'package:hollow/src/ui/components/saved_messages_avatar.dart';
import 'package:hollow/src/ui/components/server_avatar.dart';
import 'package:hollow/src/ui/components/server_icon_image.dart';
import 'package:hollow/src/ui/components/status_dot.dart';
import 'package:hollow/src/ui/mobile/mobile_call_chrome.dart';
import 'package:hollow/src/ui/shell/bottom_bar.dart';
import 'package:hollow/src/ui/shell/friends_bar.dart';
import 'package:hollow/src/ui/shell/server_strip.dart';
import 'package:hollow/src/ui/shop/shop_art.dart';
import 'package:hollow/src/ui/sidebar/peer_card.dart';
import 'package:visibility_detector/visibility_detector.dart';

import 'test_app.dart';
import 'test_data.dart';

final _talking = Provider<bool>((_) => true);
const _sceneKey = ValueKey('corner-scene');
const _cid = 'cid-1';

/// Answers every FFI call with nothing.
class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Future.value(null);
}

class _Avatars extends AvatarNotifier {
  final Uint8List bytes;
  _Avatars(this.bytes);
  @override
  Map<String, Uint8List> build() => {kFriendPeerId1: bytes};
  @override
  Future<void> loadAvatar(String peerId) async {}
}

class _ServerAvatars extends ServerAvatarNotifier {
  final Uint8List bytes;
  _ServerAvatars(this.bytes);
  @override
  Map<String, Uint8List> build() => {'s1': bytes, 's3': bytes};
}

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => {
        for (var i = 0; i < 7; i++)
          's$i': ServerInfo(serverId: 's$i', name: 'Server $i'),
      };
}

class _Strip extends ServerStripLayoutNotifier {
  @override
  List<StripItem> build() => const [
        ServerStripItem(serverId: 's0'),
        ServerStripItem(serverId: 's1'),
        FolderStripItem(
            id: 'f', name: 'Folder', serverIds: ['s2', 's3', 's4', 's5']),
      ];
}

/// Files and pictures the scene shows, made once per test file.
class CornerScene {
  CornerScene._(this.dir, this.picture);
  final Directory dir;
  final Uint8List picture;

  static Future<CornerScene> create() async {
    TestWidgetsFlutterBinding.ensureInitialized();
    RustLib.initMock(api: _Api());
    VisibilityDetectorController.instance.updateInterval = Duration.zero;
    final recorder = ui.PictureRecorder();
    final canvas = Canvas(recorder);
    const side = 96.0;
    canvas.drawRect(
        const Rect.fromLTWH(0, 0, side, side),
        Paint()
          ..shader = ui.Gradient.linear(Offset.zero, const Offset(side, side),
              const [Color(0xFFEB6F92), Color(0xFFF6C177)]));
    canvas.drawCircle(const Offset(side / 2, side / 2), side / 4,
        Paint()..color = const Color(0xFF31406B));
    final image = await recorder.endRecording().toImage(96, 96);
    final data = await image.toByteData(format: ui.ImageByteFormat.png);
    final scene = CornerScene._(
        Directory.systemTemp.createTempSync('hollow_corners'),
        data!.buffer.asUint8List());
    File(scene.path('photo.png')).writeAsBytesSync(scene.picture);
    AtRest.debugReadImage = (_) async => scene.picture;
    AtRest.debugRead = (_) async => scene.picture;
    return scene;
  }

  void dispose() {
    AtRest.debugReadImage = null;
    AtRest.debugRead = null;
    dir.deleteSync(recursive: true);
  }

  String path(String name) => '${dir.path}${Platform.pathSeparator}$name';

  FileAttachment _file(String name,
      {bool image = false,
      bool here = false,
      int? w = 400,
      int? h = 300,
      int? expiredAt}) {
    return FileAttachment(
      fileId: name,
      fileName: name,
      fileExt: name.split('.').last,
      mimeType: 'application/octet-stream',
      sizeBytes: 66000,
      isImage: image,
      width: w,
      height: h,
      totalChunks: here ? 1 : 0,
      chunksReceived: here ? 1 : 0,
      isComplete: here,
      diskPath: here ? path('photo.png') : null,
      expiredAt: expiredAt,
    );
  }

  Widget _attachment(FileAttachment file) =>
      FileAttachmentWidget(attachment: file, messageId: 'm', senderId: 'p');

  Widget _album(int n, {bool video = false}) => AlbumBubble(items: [
        for (var i = 0; i < n; i++)
          AlbumItem(
            attachment: video && i == 0
                ? _file('a.mp4')
                : _file('a$i.png', image: true, here: true),
            messageId: 'm$i',
            senderId: 'p',
            timestampMs: 0,
            isMine: false,
          ),
      ]);

  Widget _link({required bool large}) => LinkPreviewCard(
        messageId: 'm',
        preview: network_api.LinkPreviewRef(
          url: 'https://example.com/thing',
          title: 'A page title',
          description: 'Some description text',
          domain: 'example.com',
          siteName: 'Example',
          thumbWebpB64: base64Encode(picture),
          // Tall, so the poster sits inside the card.
          thumbW: 300,
          thumbH: 600,
          kind: large ? 'large' : null,
          author: large ? 'Ada' : null,
        ),
      );

  static CallPerson _person() => CallPerson(
        id: kFriendPeerId1,
        master: kFriendPeerId1,
        isSelf: false,
        name: 'Mira',
        muted: false,
        speaking: _talking,
      );

  /// Name, widget, window.
  late final Map<String, (Widget Function(), Size)> surfaces = {
    'avatar, picture, 20 px': (
      () => const HollowAvatar(peerId: kFriendPeerId1, size: 20),
      _small
    ),
    'avatar, picture, 36 px': (
      () => const HollowAvatar(peerId: kFriendPeerId1, size: 36),
      _small
    ),
    'avatar, initials, 72 px': (
      () => const HollowAvatar(peerId: kFriendPeerId2, size: 72),
      _small
    ),
    'avatar, built-in frame, 40 px': (
      () => const HollowAvatar(
          peerId: kFriendPeerId1, size: 40, frameId: 'b:40'),
      _small
    ),
    'server avatar, 32 px': (
      () => const ServerAvatar(serverId: 's1', name: 'Server 1', size: 32),
      _small
    ),
    'server icon, 44 px': (
      () => const ServerIconImage(
          serverId: 's1', size: 44, fallback: Text('S')),
      _small
    ),
    'saved messages, 32 px': (
      () => const SavedMessagesAvatar(size: 32),
      _small
    ),
    'loading avatar, 36 px': (
      () => const HollowSkeleton.circle(36),
      _small
    ),
    for (final size in [20.0, 32.0, 48.0, 72.0, 96.0])
      'presence avatar, ${size.round()} px': (
        () => PresenceAvatar(
            peerId: kFriendPeerId1,
            size: size,
            online: true,
            ring: Colors.black),
        _small
      ),
    'call avatar, speaking': (
      () => CallPersonTile(person: _person(), size: CallTileSize.compact),
      _small
    ),
    'phone call avatar, speaking': (
      () => MobileCallFace(person: _person(), size: 96),
      _small
    ),
    'phone call avatar, wide ring': (
      () => MobileCallFace(person: _person(), size: 96, largeRing: true),
      _small
    ),
    'profile card': (
      () => ProfileIdentityColumn(
          peerId: kFriendPeerId1,
          density: ProfileCardDensity.compact,
          width: kProfileCompactWidth,
          dismissHost: () {}),
      const Size(500, 700)
    ),
    'DM panel': (
      () => const SizedBox(
          width: 320,
          height: 800,
          child: DmProfilePanel(peerId: kFriendPeerId1)),
      const Size(500, 900)
    ),
    'dock': (() => const BottomBar(), const Size(1200, 200)),
    'server strip': (
      () => const SizedBox(
          height: 700, child: Row(children: [ServerStrip()])),
      const Size(300, 720)
    ),
    'friends bar': (
      () => const SizedBox(height: 60, child: FriendsBar()),
      const Size(1200, 200)
    ),
    'peer card': (
      () => SizedBox(
          width: 260,
          child: PeerCard(
              peerId: kFriendPeerId1,
              isSelected: false,
              isEncrypted: false,
              lastMessage: null,
              formatTime: (_) => '',
              onTap: () {})),
      _wide
    ),
    'shop artist': (
      () => const ShopArtistFace(hash: '', size: 40),
      _small
    ),
    'picture': (
      () => _attachment(_file('a.png', image: true, here: true)),
      _wide
    ),
    'picture, wide and low': (
      () => _attachment(_file('a.png', image: true, here: true, w: 1500, h: 200)),
      _wide
    ),
    'picture, size unknown': (
      () => _attachment(
          _file('a.png', image: true, here: true, w: null, h: null)),
      _wide
    ),
    'picture, not here': (
      () => _attachment(_file('a.png', image: true)),
      _wide
    ),
    'picture, expired': (
      () => _attachment(_file('a.png', image: true, expiredAt: 1)),
      _wide
    ),
    'file': (() => _attachment(_file('a.pdf')), _wide),
    'video': (() => _attachment(_file('a.mp4')), _wide),
    'voice': (() => _attachment(_file('a.ogg')), _wide),
    'sticker pack': (() => _attachment(_file('a.hollow-pack')), _wide),
    for (final n in [2, 3, 4, 5, 6, 9])
      'album of $n': (() => _album(n), _wide),
    'album with a video': (() => _album(2, video: true), _wide),
    'link card': (() => _link(large: false), _wide),
    'link card, post': (() => _link(large: true), const Size(700, 900)),
    'Hollow link card': (
      () => const HollowLinkCard(
          link: HollowLink(
              type: HollowLinkType.serverInvite,
              fullUrl: 'hollow://join/s99',
              id: 's99')),
      _wide
    ),
    'staged link card': (
      () => StagedLinkPreviewCard(
          url: 'https://example.com',
          preview: null,
          loading: false,
          onDismiss: () {}),
      _wide
    ),
    for (final n in [1, 2])
      'staged files, $n': (
        () => StagedAttachmentStrip(
              items: [
                for (var i = 0; i < n; i++)
                  StagedAttachment(
                      path: path('photo.png'),
                      name: i == 0 ? 'photo.png' : 'notes.pdf',
                      sizeBytes: 1),
              ],
              onRemove: (_) {},
              onReorder: (_, _) {},
            ),
        _wide
      ),
    'GIF': (
      () => const ChatAssetBlock(
          asset: (kind: 'g', hash: _cid, w: 300, h: 200)),
      _wide
    ),
    'sticker': (
      () => const ChatAssetBlock(
          asset: (kind: 's', hash: _cid, w: 160, h: 160)),
      _wide
    ),
  };

  static const _small = Size(200, 200);
  static const _wide = Size(700, 500);

  Future<void> pump(WidgetTester tester, String surface, ThemeData theme) async {
    final (build, size) = surfaces[surface]!;
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      key: UniqueKey(),
      overrides: hollowTestOverrides(extra: [
        avatarProvider.overrideWith(() => _Avatars(picture)),
        serverAvatarProvider.overrideWith(() => _ServerAvatars(picture)),
        serverListProvider.overrideWith(_Servers.new),
        serverStripLayoutProvider.overrideWith(_Strip.new),
        selectedServerProvider.overrideWith((_) => 's0'),
        emoteBytesProvider(_cid).overrideWith((_) async => picture),
        overallConnectionProvider
            .overrideWithValue(OverallConnection.connected),
      ]),
      child: MaterialApp(
        debugShowCheckedModeBanner: false,
        theme: theme,
        home: Scaffold(
          body: Center(
            child: RepaintBoundary(key: _sceneKey, child: build()),
          ),
        ),
      ),
    ));
    await tester.pump();
    // Image decodes run outside the test's own clock.
    await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 40)));
    await tester.pump(const Duration(milliseconds: 300));
  }

  Future<Uint8List> pixels(WidgetTester tester) async {
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(_sceneKey));
    return (await tester.runAsync(() async {
      final image = await boundary.toImage(pixelRatio: 2);
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      return data!.buffer.asUint8List();
    }))!;
  }

  /// Every rounded or round thing the surface draws, in tree order, and how
  /// far in from its corner each status dot sits.
  List<String> corners(WidgetTester tester) {
    final out = <String>[];
    void visit(Element e) {
      final w = e.widget;
      final box = e.renderObject;
      if (box is RenderBox && box.hasSize) {
        // Only a square's size: the others follow text, which each platform
        // measures its own way.
        final size = box.size.width == box.size.height
            ? ' ${_n(box.size.width)}'
            : '';
        switch (w) {
          case ClipRRect():
            out.add('clip$size ${_radius(w.borderRadius)}');
          case DecoratedBox(:final BoxDecoration decoration)
              when decoration.shape == BoxShape.circle ||
                  decoration.borderRadius != null:
            out.add('box$size '
                '${decoration.shape == BoxShape.circle ? 'disc' : _radius(decoration.borderRadius!)}');
          case AvatarFrame():
            out.add('frame$size r${_n(w.radius)}');
          case HollowFocusRing():
            out.add('focus$size ${_radius(w.borderRadius)}');
          case StatusDot():
            RenderBox? stack;
            e.visitAncestorElements((a) {
              if (a.widget is Stack) stack = a.renderObject! as RenderBox;
              return stack == null;
            });
            // A dot in a line of text sits on no avatar.
            if (stack == null) break;
            final gap = stack!.localToGlobal(stack!.size.bottomRight(Offset.zero)) -
                box.localToGlobal(box.size.bottomRight(Offset.zero));
            if (gap.distance < 48) out.add('dot$size in ${_n(gap.dx)},${_n(gap.dy)}');
        }
      }
      e.visitChildren(visit);
    }

    tester.element(find.byKey(_sceneKey)).visitChildren(visit);
    return out;
  }

  static String _n(double v) =>
      v == v.roundToDouble() ? '${v.round()}' : v.toStringAsFixed(1);

  static String _radius(BorderRadiusGeometry geometry) {
    final r = geometry.resolve(TextDirection.ltr);
    final all = [r.topLeft, r.topRight, r.bottomLeft, r.bottomRight]
        .map((c) => _n(c.x))
        .toList();
    return all.toSet().length == 1 ? 'r${all.first}' : 'r${all.join('/')}';
  }
}
