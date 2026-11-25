/// AR-28: a file on disk reaches Flutter's decoder only through `AttachmentImage`
/// (Rust's image check first), never `Image.file` or `FileImage`, which decode any
/// bytes natively. Bytes in memory reach it only at the sites listed below, each
/// with where its bytes come from.
library;

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// Every way lib/ hands encoded bytes to Skia, plus the public widgets and helpers
/// that take bytes and decode them and the caches those widgets paint from, so a
/// new caller counts as a new site too. Tear-offs count like calls.
final _rawDecode = RegExp(
  r'\b(?:MemoryImage|NetworkImage|AnimatedGifImage|ShowcaseCover'
  r'|ShowcaseArtwork|ShowcaseWideArtwork|ShowcaseBlockView)\s*(?:\(|\.\s*new\b)'
  r'|\b(?:Image\s*\.\s*(?:memory|network)|FadeInImage\s*\.\s*memory\w*'
  r'|instantiateImageCodec\w*|decodeImageFromList'
  r'|ImmutableBuffer\s*\.\s*from\w+|ImageDescriptor\s*\.\s*\w+'
  r'|showGameCardDialog|showcaseImageStats|renderOsCallAvatar)\b'
  r'|\bimageBytes\s*:'
  r'|\.\s*(?:setAvatar|seed|applyLocalWrite)\s*\('
  r'|\bguestServer\w*Provider\s*\.\s*notifier\s*\)\s*\.\s*'
  r'(?:state\s*=(?!=)|update\s*\()',
);

/// Gated = the bytes passed `image_gate` (`shown`, `rail_blob_shown`,
/// `read_at_rest_image`, `judge_for_ffi`, `guest_event_checked`, the catalog and
/// shop fetches) or Rust's own re-encode (`peer_thumb_for_display`). Own = bytes
/// this device picked, captured or encoded. A catalog our own search asked is
/// gated too: its art comes from strangers upstream.
const _allowed = <String, (int, String)>{
  'lib/src/core/providers/event_provider.dart': (3,
      'gated: guest server icon, banner and sender avatars (guest_event_checked)'),
  'lib/src/core/providers/owned_art_provider.dart':
      (4, 'gated: worn shop art via get_emote_bytes (rail_blob_shown)'),
  'lib/src/core/providers/profile_draft_provider.dart':
      (1, 'own: our animation as process_and_store re-encoded it'),
  'lib/src/core/providers/background_provider.dart':
      (3, 'own: the chat background the user picked'),
  'lib/src/core/services/os_call_avatar.dart':
      (3, 'the draw itself (renderOsCallAvatar): what its callers pass'),
  'lib/src/core/services/os_call_service.dart': (
    2,
    'gated: the call face via get_avatar and the room picture via '
        'get_server_avatar (both shown), the only reads the file makes'
  ),
  'lib/src/ui/chat/dm_profile_panel.dart':
      (1, 'gated: banner via get_banner, its animation via rail_blob_shown'),
  'lib/src/ui/chat/emoji_picker.dart':
      (1, 'own: the picked file before processing'),
  'lib/src/ui/chat/emote_image.dart':
      (2, 'gated: rail blobs via get_emote_bytes (rail_blob_shown)'),
  'lib/src/ui/chat/file_attachment_widget.dart':
      (1, 'gated: the blur thumb is re-encoded by peer_thumb_for_display'),
  'lib/src/ui/chat/gif_picker.dart':
      (2, 'gated: GIF previews via fetch_catalog_preview (image_shown)'),
  'lib/src/ui/chat/link_preview_card.dart':
      (2, 'gated: the card thumb is re-encoded by peer_thumb_for_display'),
  'lib/src/ui/chat/staged_link_preview_card.dart':
      (1, 'own: our fetcher built the card with our encoder'),
  'lib/src/ui/chat/sticker_picker.dart':
      (2, 'gated: sticker previews via fetch_catalog_preview (image_shown)'),
  'lib/src/ui/chat/video_message_bubble.dart':
      (2, 'gated: the poster is re-encoded by peer_thumb_for_display'),
  'lib/src/ui/components/animated_gif_image.dart':
      (2, 'the widget itself; every caller is counted here'),
  'lib/src/ui/components/attachment_image.dart':
      (2, 'gated: AtRestImageProvider reads via read_at_rest_image'),
  'lib/src/ui/components/catalog_preview_image.dart':
      (1, 'gated: FFZ and IGDB previews via fetch_catalog_preview (image_shown)'),
  'lib/src/ui/components/avatar_frame.dart':
      (2, 'gated: frame art via get_emote_bytes; seeded from the callers listed'),
  'lib/src/ui/components/hollow_avatar.dart':
      (4, 'gated: get_avatar and the rail; imageBytes only from own callers'),
  'lib/src/ui/components/profile_identity_column.dart':
      (1, 'gated: banner via get_banner, its animation via rail_blob_shown'),
  'lib/src/ui/components/server_folder_popup.dart':
      (1, 'gated: server icons via get_server_avatar (shown)'),
  'lib/src/ui/components/server_icon_image.dart':
      (2, 'gated: get_server_avatar (shown) and get_server_avatar_anim (rail)'),
  'lib/src/ui/components/showcase_blocks.dart':
      (16, 'gated: get_showcase_assets (judge_for_ffi); own: the editor draft'),
  'lib/src/ui/components/showcase_image_stats.dart':
      (2, 'the helper itself; its one caller is game_card_dialog'),
  'lib/src/ui/dialogs/avatar_frame_picker.dart':
      (1, 'own: our frame as process_and_store re-encoded it'),
  'lib/src/ui/dialogs/game_card_dialog.dart':
      (5, 'gated: showcase assets passed in by showcase_blocks'),
  'lib/src/ui/dialogs/image_crop_dialog.dart':
      (3, 'own: the image the user picked to crop'),
  'lib/src/ui/dialogs/screen_share_dialog.dart':
      (1, 'own: thumbnails of our own capture sources'),
  'lib/src/ui/dialogs/showcase_editor.dart':
      (2, 'own: the editor draft (own assets and own processed picks)'),
  'lib/src/ui/dialogs/showcase_editor_blocks.dart':
      (3, 'own: the editor draft (own assets and own processed picks)'),
  'lib/src/ui/dialogs/showcase_editor_phone.dart':
      (2, 'own: the editor draft (own assets and own processed picks)'),
  'lib/src/ui/guest/guest_server_sidebar.dart':
      (2, 'gated: guest_event_checked, else the member caches above'),
  'lib/src/ui/media/media_strip.dart':
      (1, 'gated: the poster is re-encoded by peer_thumb_for_display'),
  'lib/src/ui/media/media_video_page.dart':
      (1, 'gated: the poster is re-encoded by peer_thumb_for_display'),
  'lib/src/ui/mobile/mobile_image_crop_route.dart':
      (3, 'own: the image the user picked to crop'),
  'lib/src/ui/server_settings/pages/overview_page.dart':
      (11, 'own: the picked icon or banner, seeded as sent; gated: the rail'),
  'lib/src/ui/settings/appearance_section.dart':
      (1, 'own: the background the user picked to crop'),
  'lib/src/ui/settings/pages/profile_page.dart':
      (4, 'own: the profile draft; gated: our banner via get_banner'),
  'lib/src/ui/settings/profile_section.dart':
      (2, 'own: the profile draft; gated: our banner via get_banner'),
  'lib/src/ui/settings/stream_overlay/overlay_look_editor.dart':
      (2, 'gated: overlay_image_bytes (shown)'),
  'lib/src/ui/shell/channel_sidebar.dart':
      (1, 'gated: the server banner via get_server_banner (rail)'),
  'lib/src/ui/mobile/server/mobile_server_route.dart':
      (1, 'gated: the server banner via get_server_banner (rail), as the sidebar'),
  'lib/src/ui/components/wallpaper_backdrop.dart':
      (1, 'own: the chat background the user picked'),
  'lib/src/ui/shop/hollowpack_import.dart':
      (2, 'gated: what the import stored, via get_emote_bytes'),
  'lib/src/ui/shop/owned_art_panel.dart':
      (3, 'gated: owned art and seeded frames via get_emote_bytes'),
  'lib/src/ui/shop/shop_art.dart':
      (6, 'gated: shop art, its seeded frame and the artist face via fetch_shop_art (image_shown) and our banner'),
};

/// The FFI reads in [source] other than the log line, as `module.function`;
/// comment lines are left out.
Set<String> callPictureReads(String source) => {
      for (final m in RegExp(r'\b(\w+_api)\s*\.\s*(\w+)\s*\(')
          .allMatches(_code(source)))
        if ('${m[1]}.${m[2]}' != 'network_api.logFromDart') '${m[1]}.${m[2]}',
    };

/// Byte sources in [source] that bypass the FFI getters: a file read or a
/// decoded setting string.
List<String> callPictureLeaks(String source) => [
      for (final m in RegExp(
              r"\bbase64Decode\b|\bbase64\s*\.\s*decode\b|\breadAsBytes\w*"
              r"|\bFile\s*\(|import\s+'dart:io'|\bgetServerSetting\b")
          .allMatches(_code(source)))
        m[0]!,
    ];

String _code(String source) => source
    .replaceAll('\r\n', '\n')
    .split('\n')
    .where((l) => !l.trimLeft().startsWith('//'))
    .join('\n');

String _read(String path) => File(path).readAsStringSync();

/// Raw-decode sites in [source], comment lines left out; a call may span lines.
int rawDecodeSites(String source) => _sites(_rawDecode, source);

int _sites(RegExp pattern, String source) => pattern
    .allMatches(source
        .replaceAll('\r\n', '\n')
        .split('\n')
        .where((l) => !l.trimLeft().startsWith('//'))
        .join('\n'))
    .length;

/// Every way lib/ hands image bytes or an image file to an OS notification, whose
/// native decoder (BitmapFactory, ImageIO, the Windows shell) parses them.
final _osNotificationImage = RegExp(
  r'\b(?:ByteArrayAndroidBitmap|ByteArrayAndroidIcon|FilePathAndroidBitmap'
  r'|BitmapFilePathAndroidIcon|ContentUriAndroidIcon|BigPictureStyleInformation'
  r'|DarwinNotificationAttachment|WindowsImage|ByteDataLinuxIcon'
  r'|FilePathLinuxIcon)\s*(?:\(|\.\s*new\b)',
);

/// Each site with where its bytes come from. A peer's avatar reaches one only as
/// `get_push_profile` returns it: a PNG Rust drew from the checked avatar's first
/// frame (`notification_icon`), never the bytes the peer sent.
const _osNotificationImageSites = <String, (int, String)>{
  'lib/src/core/services/push_notification_service.dart':
      (2, 'ours: the large icon and the iOS attachment are get_push_profile\'s PNG'),
  'lib/src/core/services/desktop_notification_service.dart':
      (2, 'ours: the macOS attachment and Windows logo are get_push_profile\'s PNG'),
};

/// The files that build OS notifications (the iOS push hints feed the
/// Notification Service Extension's attachment).
const _osNotificationFiles = [
  'lib/src/core/services/push_notification_service.dart',
  'lib/src/core/services/desktop_notification_service.dart',
  'lib/src/core/services/linux_notifier.dart',
  'lib/src/core/providers/system_notification_provider.dart',
  'lib/src/core/services/push_hints_cache.dart',
];

/// The only image-carrying calls a notification file may make: our PNG of a
/// checked avatar (`getPushProfile`, `getNotificationAvatar`), and in the push
/// hints a name read whose profile Rust sends with no image bytes.
const _notificationImageCalls = {'getPushProfile', 'getNotificationAvatar'};
const _notificationImageCallsIn = {
  'lib/src/core/services/push_hints_cache.dart': {'getProfileLight'},
};

/// A bare call or one on a generated FFI module (`storage_api.`), never a method
/// on some other object (`file.readAsBytes`).
final _imageCall = RegExp(
    r'(?:(?<=\b\w+_api\s*\.\s*)|(?<![\w.$]))((?:get|read|load|fetch)\w*(?:Avatar|Banner|Image|Images|Icon|Picture'
    r'|Bytes|Profile|Profiles|Blob|Emote|Showcase|Thumb)\w*|readAtRest\w*'
    r'|overlayImageBytes)\s*\(');
final _imageProvider =
    RegExp(r'\b\w*(?:[aA]vatar|[bB]anner|[iI]mage|[eE]mote)\w*Provider\b');
final _imageField =
    RegExp(r'([A-Za-z_]\w*|[\)\]])\s*\??\.\s*(?:avatarBytes|bannerBytes)\b');

/// Ways [source] could hand an OS notification an image that is not our PNG: an
/// image call off the allow-list, an image provider, or an `avatarBytes` /
/// `bannerBytes` read from anything but a `getPushProfile` result. Comment lines
/// are left out.
List<String> notificationImageLeaks(String source,
    {Set<String> alsoAllowed = const {}}) {
  final code = source
      .replaceAll('\r\n', '\n')
      .split('\n')
      .where((l) => !l.trimLeft().startsWith('//'))
      .join('\n');
  final leaks = <String>[];
  for (final m in _imageCall.allMatches(code)) {
    final name = m.group(1)!;
    if (!_notificationImageCalls.contains(name) &&
        !alsoAllowed.contains(name)) {
      leaks.add('$name(');
    }
  }
  for (final m in _imageProvider.allMatches(code)) {
    leaks.add(m.group(0)!);
  }
  for (final m in _imageField.allMatches(code)) {
    final on = m.group(1)!;
    final bound = RegExp('\\b${RegExp.escape(on)}\\s*=\\s*await\\s+\\w+_api\\s*\\.'
            '\\s*getPushProfile\\s*\\(')
        .hasMatch(code);
    if (!bound) leaks.add(m.group(0)!);
  }
  return leaks;
}

void main() {
  test('no widget decodes a file straight from disk', () {
    final offenders = <String>[];
    for (final f in Directory('lib').listSync(recursive: true).whereType<File>()) {
      if (!f.path.endsWith('.dart') || f.path.contains('/rust/')) continue;
      final lines = f.readAsLinesSync();
      for (var i = 0; i < lines.length; i++) {
        final line = lines[i];
        if (line.trimLeft().startsWith('//')) continue;
        if (line.contains('Image.file(') || line.contains('FileImage(')) {
          offenders.add('${f.path}:${i + 1}');
        }
      }
    }
    expect(offenders, isEmpty);
  });

  test('catalog previews reach Skia only through Rust\'s checked fetch', () {
    final offenders = <String>[];
    for (final f in Directory('lib').listSync(recursive: true).whereType<File>()) {
      final path = f.path.replaceAll(r'\', '/');
      if (!path.endsWith('.dart') || path.startsWith('lib/src/rust/')) continue;
      final lines = f.readAsLinesSync();
      for (var i = 0; i < lines.length; i++) {
        if (lines[i].trimLeft().startsWith('//')) continue;
        if (RegExp(r'\bImage\s*\.\s*network\b|\bNetworkImage\b').hasMatch(lines[i])) {
          offenders.add('$path:${i + 1}');
        }
      }
    }
    expect(offenders, isEmpty,
        reason: 'a network image decodes whatever the host sends, unchecked');
    final cache = File('lib/src/core/services/gif_thumb_cache.dart').readAsStringSync();
    expect(cache, isNot(contains('HttpClient')),
        reason: 'picker previews must come from fetch_catalog_preview');
    expect(cache, contains('fetchCatalogPreview('));
  });

  test('the scan sees every raw decode form and skips comments', () {
    expect(rawDecodeSites('Image.memory(b)'), 1);
    expect(rawDecodeSites('Image .memory (b)'), 1);
    expect(rawDecodeSites('image: MemoryImage(b)'), 1);
    expect(rawDecodeSites('Image.network(u)'), 1);
    expect(rawDecodeSites('await ui.instantiateImageCodec(b, targetWidth: 4)'), 1);
    expect(rawDecodeSites('ui.instantiateImageCodecFromBuffer(buf)'), 1);
    expect(rawDecodeSites('decodeImageFromList(b)'), 1);
    expect(rawDecodeSites('ui.ImmutableBuffer.fromUint8List(b)'), 1);
    expect(rawDecodeSites('ui.ImageDescriptor.encoded(buf)'), 1);
    expect(rawDecodeSites('AnimatedGifImage(bytes: b)'), 1);
    expect(rawDecodeSites('HollowAvatar(peerId: p, imageBytes: b)'), 1);
    expect(rawDecodeSites('return renderOsCallAvatar(bytes);'), 1);
    expect(rawDecodeSites('// Image.memory(b)\n  /// AnimatedGifImage(bytes: b)'), 0);
    expect(rawDecodeSites('Image(image: AtRestImageProvider(p))'), 0);
    expect(rawDecodeSites('AttachmentImage(path: p)\r\nChatAssetImage(hash: h)'), 0);
    expect(rawDecodeSites('final MemoryImage? cached;\nvoid seed(String h) {}'), 0);
  });

  test('the scan sees tear-offs, split calls and the caches widgets paint from',
      () {
    for (final site in [
      'decode(await ui.ImmutableBuffer.fromFilePath(path))',
      'bytes.map(MemoryImage.new)',
      'MemoryImage.new(bytes)',
      'FadeInImage.memoryNetwork(placeholder: bytes, image: url)',
      'ref.read(avatarProvider.notifier).setAvatar(peer, bytes)',
      'ref.read(avatarFrameProvider.notifier).seed(hash, bytes)',
      'ref.read(serverAvatarProvider.notifier).applyLocalWrite(sid, bytes)',
      'Image\n    .memory(bytes)',
      'items.map(Image.memory)',
      'ref.read(profileAnimProvider.notifier).seed(hash, bytes)',
      'ref.read(serverBannerProvider.notifier).applyLocalWrite(sid, bytes)',
      'ref.read(guestServerAvatarProvider.notifier).state = map',
      'ref.read(guestServerBannerProvider.notifier).update((m) => m)',
    ]) {
      expect(rawDecodeSites(site), 1, reason: site);
    }
    expect(rawDecodeSites('if (ref.read(guestServerAvatarProvider.notifier).state == m) {}'),
        0);
  });

  test('a push banner icon is never the peer\'s encoded bytes', () {
    final found = <String, int>{};
    for (final f in Directory('lib').listSync(recursive: true).whereType<File>()) {
      final path = f.path.replaceAll(r'\', '/');
      if (!path.endsWith('.dart') || path.startsWith('lib/src/rust/')) continue;
      final n = _sites(_osNotificationImage, f.readAsStringSync());
      if (n > 0) found[path] = n;
    }
    final drift = <String>[
      for (final e in found.entries)
        if (_osNotificationImageSites[e.key]?.$1 != e.value)
          '${e.key}: ${e.value} site(s), listed '
              '${_osNotificationImageSites[e.key]?.$1 ?? 0}',
      for (final path in _osNotificationImageSites.keys)
        if (!found.containsKey(path)) '$path: listed but has no site now',
    ];
    expect(drift, isEmpty,
        reason: 'An OS decoder never parses a peer\'s bytes: hand it only '
            'getPushProfile\'s avatar (Rust notification_icon), then list the '
            'site here.');

    for (final path in _osNotificationFiles) {
      expect(
          notificationImageLeaks(File(path).readAsStringSync(),
              alsoAllowed: _notificationImageCallsIn[path] ?? const {}),
          isEmpty,
          reason: '$path may hand an OS notification only our PNG: '
              'getPushProfile\'s avatarBytes or getNotificationAvatar');
    }
    expect(
        File('lib/src/core/providers/system_notification_provider.dart')
            .readAsStringSync(),
        contains('getPushProfile('));
    expect(
        File('lib/src/core/services/push_hints_cache.dart').readAsStringSync(),
        contains('getNotificationAvatar('));
  });

  test('the notification allow-list sees every way around it', () {
    for (final leak in [
      'final b = (await storage_api.getProfile(peerId: id))?.avatarBytes;',
      'final p = await storage_api.getProfileLight(peerId: id);\nuse(p?.avatarBytes);',
      'use(ref.read(profileProvider)[id]?.avatarBytes);',
      'final all = await storage_api.getAllProfiles();',
      'await storage_api.getAvatar(peerId: id)',
      'await at_rest_api.readAtRestImage(path: p)',
      'await overlay_api.overlayImageBytes(hash: h)',
      'ref.watch(avatarProvider)',
      'final b = await storage_api.getBanner(peerId: id);',
    ]) {
      expect(notificationImageLeaks(leak), isNotEmpty, reason: leak);
    }
    for (final ok in [
      'final profile = await network_api.getPushProfile(peerId: s, withAvatar: true);\n'
          'use(profile?.avatarBytes);',
      'final profile =\n    await network_api.getPushProfile(peerId: s, withAvatar: true);\n'
          'use(profile?.avatarBytes != null);',
      'final b = await storage_api.getNotificationAvatar(peerId: p);',
      '// final b = await storage_api.getAvatar(peerId: p);',
      'push.showLocalDmNotification(avatarBytes: avatarBytes);',
    ]) {
      expect(notificationImageLeaks(ok), isEmpty, reason: ok);
    }
    expect(
        notificationImageLeaks('await storage_api.getProfileLight(peerId: p)',
            alsoAllowed: {'getProfileLight'}),
        isEmpty);
  });

  test('the notification scan sees each form and skips comments', () {
    for (final site in [
      'largeIcon = ByteArrayAndroidBitmap(bytes)',
      'ByteArrayAndroidIcon.new(bytes)',
      'FilePathAndroidBitmap(path)',
      'BigPictureStyleInformation(FilePathAndroidBitmap.new(p))',
      '[DarwinNotificationAttachment(path, identifier: "a")]',
      'WindowsImage(\n  uri, altText: "a")',
    ]) {
      expect(_sites(_osNotificationImage, site), greaterThanOrEqualTo(1),
          reason: site);
    }
    expect(_sites(_osNotificationImage, '// ByteArrayAndroidBitmap(b)'), 0);
    expect(_sites(_osNotificationImage, 'final images = <WindowsImage>[];'), 0);
  });

  // The Android call notification draws whatever the OS call service hands
  // renderOsCallAvatar, so that file may read image bytes only through the two
  // gated getters (AR-28; HOL-SEC-155 rides on the same pictures).
  test('the call notification pictures come only from the gated getters', () {
    expect(callPictureReads(_read('lib/src/core/services/os_call_service.dart')),
        {'storage_api.getAvatar', 'crdt_api.getServerAvatar'});
    expect(
        callPictureLeaks(_read('lib/src/core/services/os_call_service.dart')),
        isEmpty);
  });

  test('the call picture scan sees a swapped or extra byte source', () {
    const gated = '''
      final b = await storage_api.getAvatar(peerId: m);
      network_api.logFromDart(message: l);
      return await crdt_api.getServerAvatar(serverId: s);
    ''';
    expect(callPictureReads(gated),
        {'storage_api.getAvatar', 'crdt_api.getServerAvatar'});
    expect(callPictureLeaks(gated), isEmpty);
    const swapped = '''
      (sid) async => base64Decode(
          await crdt_api.getServerSetting(serverId: sid, key: 'server_avatar'))
    ''';
    expect(callPictureReads(swapped), {'crdt_api.getServerSetting'});
    expect(callPictureLeaks(swapped), isNotEmpty);
    expect(callPictureLeaks("import 'dart:io';"), isNotEmpty);
    expect(callPictureLeaks('await File(p).readAsBytes()'), isNotEmpty);
    expect(callPictureReads('// storage_api.getBanner(peerId: m)'), isEmpty);
  });

  test('every raw-bytes decode site is listed with where its bytes come from',
      () {
    final found = <String, int>{};
    for (final f in Directory('lib').listSync(recursive: true).whereType<File>()) {
      final path = f.path.replaceAll(r'\', '/');
      if (!path.endsWith('.dart') || path.startsWith('lib/src/rust/')) continue;
      final n = rawDecodeSites(f.readAsStringSync());
      if (n > 0) found[path] = n;
    }
    final drift = <String>[
      for (final e in found.entries)
        if (_allowed[e.key]?.$1 != e.value)
          '${e.key}: ${e.value} site(s), listed ${_allowed[e.key]?.$1 ?? 0}',
      for (final path in _allowed.keys)
        if (!found.containsKey(path)) '$path: listed but has no site now',
    ];
    expect(drift, isEmpty,
        reason: 'A peer image reaches Skia only after image_gate (AR-28). '
            'Route new bytes through it (AttachmentImage, emoteBytesProvider, '
            'the gated FFI getters), then list the site here with its source.');
  });
}
