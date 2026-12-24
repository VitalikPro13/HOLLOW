import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/audio_playback_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/vault_status_provider.dart';
import 'package:hollow/src/core/providers/video_playback_provider.dart';
import 'package:hollow/src/rust/api/network.dart' show VideoThumbRef;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/video_message_bubble.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/media/media_playback_session.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:video_player/video_player.dart';

import 'helpers/test_app.dart';

class _Api implements RustLibApi {
  final vault = <String>[];

  @override
  Future<String> crateApiCrdtVaultDownloadFile({
    required String serverId,
    required String contentId,
  }) async {
    vault.add(contentId);
    return '';
  }

  @override
  Future<void> crateApiNetworkCancelFileRequest({required String fileId}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

FileAttachment _video(String cid) => FileAttachment(
      fileId: 'f-$cid',
      fileName: 'holiday.mp4',
      fileExt: 'webp',
      mimeType: 'image/webp',
      sizeBytes: 9000,
      isImage: true,
      totalChunks: 0,
      isComplete: true,
      width: 1280,
      height: 720,
      videoThumb: VideoThumbRef(
        cid: cid,
        ext: 'mp4',
        name: 'holiday.mp4',
        size: BigInt.from(30000000),
        durMs: 60000,
      ),
    );

/// A vaulted video takes as long as it takes, and by the time it is here the
/// person may be doing something else.
void main() {
  final api = _Api();
  final controllers = <String, VideoPlayerController>{};
  // Holds the next session open back until it completes.
  Completer<void>? opening;
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.vault.clear();
    controllers.clear();
    opening = null;
    MediaPlaybackSession.debugOpen = (path) async {
      await opening?.future;
      final c = VideoPlayerController.networkUrl(Uri.parse('https://example.invalid'));
      controllers[path] = c;
      return MediaPlaybackSession.debugWrap(c, path);
    };
  });
  tearDown(() => MediaPlaybackSession.debugOpen = null);

  Future<ProviderContainer> pump(WidgetTester tester, Widget body,
      {bool light = false}) async {
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
        home: Scaffold(body: body),
      ),
    ));
    final c = ProviderScope.containerOf(
        tester.element(find.byType(VideoMessageBubble).first));
    c.read(selectedServerProvider.notifier).state = 'elsewhere';
    await tester.pump(const Duration(seconds: 1));
    return c;
  }

  Future<void> press(WidgetTester tester, ProviderContainer c, String cid,
      {Finder? at}) async {
    await tester.tap(at ?? find.byType(VideoMessageBubble).first);
    await tester.pump();
    c.read(vaultStatusProvider.notifier).onDownloadProgress('srv', cid, 'fetching', 0.2);
    await tester.pump(const Duration(milliseconds: 600));
  }

  Future<void> land(WidgetTester tester, ProviderContainer c, String cid) async {
    c.read(fileTransferProvider.notifier).onVaultDownloadComplete(cid, '/x/$cid.mp4');
    await tester.pump(const Duration(seconds: 1));
    await tester.pump(const Duration(seconds: 1));
  }

  Future<void> end(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 2));
  }

  bool plays(String cid) => controllers['/x/$cid.mp4']?.value.isPlaying ?? false;

  testWidgets('a video starts when it lands, also after a clip that ended long ago',
      (tester) async {
    final c = await pump(tester,
        Center(child: VideoMessageBubble(attachment: _video('slow'), senderId: 'ann', serverId: 'srv')));
    // The audio slot is never given back.
    c.read(currentlyPlayingAudioProvider.notifier).state = 'a-clip-that-ended';
    await press(tester, c, 'slow');
    await land(tester, c, 'slow');
    final played = plays('slow');
    await end(tester);
    expect(played, isTrue);
  });

  testWidgets('a video that lands after another one started leaves it alone',
      (tester) async {
    final c = await pump(
        tester,
        Column(children: [
          VideoMessageBubble(attachment: _video('slow'), senderId: 'ann', serverId: 'srv'),
          VideoMessageBubble(attachment: _video('next'), senderId: 'ann', serverId: 'srv'),
        ]));
    await press(tester, c, 'slow');
    await press(tester, c, 'next', at: find.byType(VideoMessageBubble).last);
    await land(tester, c, 'next');
    expect(plays('next'), isTrue);
    await land(tester, c, 'slow');
    final (slow, next) = (plays('slow'), plays('next'));
    final posters = find.byIcon(LucideIcons.play).evaluate().length;
    // It is here now, so the next press plays it.
    await tester.tap(find.byType(VideoMessageBubble).first);
    await tester.pump(const Duration(milliseconds: 100));
    final asked = api.vault.where((cid) => cid == 'slow').length;
    await end(tester);
    expect((slow, next), (false, true));
    expect(posters, 1, reason: 'the first bubble is not back at its poster');
    expect(asked, 2);
  });

  testWidgets('a voice note started meanwhile is not played over', (tester) async {
    final c = await pump(tester,
        Center(child: VideoMessageBubble(attachment: _video('slow'), senderId: 'ann', serverId: 'srv')));
    await press(tester, c, 'slow');
    // As the audio bubble takes the slot.
    c.read(currentlyPlayingAudioProvider.notifier).state = 'voice';
    await land(tester, c, 'slow');
    expect(plays('slow'), isFalse);
    // The same clip played again leaves only the video slot changed.
    await press(tester, c, 'slow');
    c.read(currentlyPlayingVideoProvider.notifier).state = null;
    await land(tester, c, 'slow');
    final played = plays('slow');
    await end(tester);
    expect(played, isFalse);
  });

  testWidgets('out of sight it does not start, half in sight it does', (tester) async {
    final scroll = ScrollController();
    addTearDown(scroll.dispose);
    final c = await pump(
        tester,
        ListView(controller: scroll, children: [
          VideoMessageBubble(attachment: _video('slow'), senderId: 'ann', serverId: 'srv'),
          const SizedBox(height: 3000),
        ]));
    // What shows is reported half a second after the frame that moved it.
    Future<void> settle() async {
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
    }

    await press(tester, c, 'slow');
    scroll.jumpTo(300);
    await settle();
    await land(tester, c, 'slow');
    expect(controllers, isEmpty, reason: 'it plays where nobody sees it');

    // Pressed with a third of it on screen, it is wanted as it is.
    scroll.jumpTo(120);
    await settle();
    final part = tester.getRect(find.byType(VideoMessageBubble));
    await tester.tapAt(Offset(part.center.dx, part.bottom - 20));
    await tester.pump(const Duration(milliseconds: 600));
    await land(tester, c, 'slow');
    final played = plays('slow');
    await end(tester);
    expect(played, isTrue);
  });

  testWidgets('what happens while the player opens counts too', (tester) async {
    final c = await pump(tester,
        Center(child: VideoMessageBubble(attachment: _video('slow'), senderId: 'ann', serverId: 'srv')));
    await press(tester, c, 'slow');
    opening = Completer<void>();
    await land(tester, c, 'slow');
    c.read(currentlyPlayingVideoProvider.notifier).state = 'another';
    opening!.complete();
    await tester.pump(const Duration(seconds: 1));
    final played = plays('slow');
    final poster = find.byIcon(LucideIcons.play).evaluate().length;
    await end(tester);
    expect((played, poster), (false, 1));
  });

  testWidgets('a double click on Stop stops', (tester) async {
    final c = await pump(tester,
        Center(child: VideoMessageBubble(attachment: _video('slow'), senderId: 'ann', serverId: 'srv')));
    await press(tester, c, 'slow');
    final at = tester.getCenter(find.text('Stop'));
    await tester.tapAt(at);
    await tester.pump(const Duration(milliseconds: 150));
    await tester.tapAt(at);
    await tester.pump(const Duration(milliseconds: 150));
    expect(api.vault, ['slow'], reason: 'the second click asked for the video again');
    await tester.pump(const Duration(milliseconds: 300));
    await tester.tapAt(at);
    await tester.pump(const Duration(milliseconds: 150));
    final asked = api.vault.length;
    await end(tester);
    expect(asked, 2, reason: 'a later press is a new one');
  });

  testWidgets('progress on its way when Stop is pressed brings nothing back',
      (tester) async {
    final c = await pump(tester,
        Center(child: VideoMessageBubble(attachment: _video('slow'), senderId: 'ann', serverId: 'srv')));
    final vault = c.read(vaultStatusProvider.notifier);
    await press(tester, c, 'slow');
    await tester.tap(find.text('Stop'));
    vault.onDownloadProgress('srv', 'slow', 'fetching', 0.21);
    await tester.pump(const Duration(seconds: 1));
    final running = c.read(vaultStatusProvider)['srv']!.activeDownloads;
    expect(running, isEmpty, reason: 'the header counts a download nobody runs');
    // The next press shows its own.
    await press(tester, c, 'slow');
    final shown = find.text('Getting the video, 20%').evaluate().length;
    await end(tester);
    expect(shown, 1);
  });

  // The theme's hover surface is near white on light, as the labels here are.
  testWidgets('controls over a video read under the pointer on a light theme',
      (tester) async {
    final c = await pump(tester,
        Center(child: VideoMessageBubble(attachment: _video('slow'), senderId: 'ann', serverId: 'srv')),
        light: true);
    final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
    await mouse.addPointer(location: Offset.zero);
    addTearDown(mouse.removePointer);
    // White ink on the brightest picture the control can lie on.
    Future<double> contrast(Finder ink, Color under) async {
      await mouse.moveTo(tester.getCenter(ink));
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      final box = tester.widget<AnimatedContainer>(find.descendant(
          of: find.ancestor(of: ink, matching: find.byType(HollowPressable)).first,
          matching: find.byType(AnimatedContainer)));
      final fill = (box.decoration as BoxDecoration).color!;
      expect(fill.a, greaterThan(0), reason: 'no hover at all');
      return 1.05 / (Color.alphaBlend(fill, under).computeLuminance() + 0.05);
    }

    await press(tester, c, 'slow');
    final scrim = Color.alphaBlend(Colors.black.withValues(alpha: 0.65), Colors.white);
    expect(await contrast(find.text('Stop'), scrim), greaterThan(4.5));
    await land(tester, c, 'slow');
    // The bar's own scrim ends at three quarters black.
    final bar = Color.alphaBlend(Colors.black.withValues(alpha: 0.75), Colors.white);
    expect(await contrast(find.byIcon(LucideIcons.pause), bar), greaterThan(4.5));
    await end(tester);
  });
}
