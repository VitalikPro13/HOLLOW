import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/media_route_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/recording_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' show UserProfile;
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/call_stage_sources.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// The call bar while watching shares (#216), through the voice room's own
/// adapter: one share, the menu for several, and the fullest bar in a narrow
/// stage. SHOT_MODE=before leaves the menu shots out, for a tree without it.
///
/// Output dir: $HOLLOW_SHOT_DIR, falling back to build/ui_screenshots.
class _Room extends VoiceChannelNotifier {
  final VoiceChannelState initial;
  _Room(this.initial);
  @override
  VoiceChannelState build() => initial;
}

class _Profiles extends ProfileNotifier {
  final Map<String, String> names;
  _Profiles(this.names);
  @override
  Map<String, UserProfile> build() => {
        for (final e in names.entries)
          e.key: UserProfile(
            peerId: e.key,
            displayName: e.value,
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

class _Recording extends RecordingNotifier {
  @override
  RecordingState build() =>
      RecordingState(isMyRecording: true, myStartedAt: DateTime.now());
}

class _Routes extends MediaRouteMapNotifier {
  @override
  Map<String, MediaRoute> build() =>
      {kFriendPeerId1: MediaRoute.direct, kFriendPeerId2: MediaRoute.relayed};
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('shot');
  final sep = Platform.pathSeparator;
  final mode = Platform.environment['SHOT_MODE'] ?? 'after';
  final outDir = '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}${sep}build${sep}ui_screenshots'}'
      '${sep}issue216';

  setUpAll(() async {
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(rootBundle
              .load('packages/lucide_icons_flutter/assets/lucide.ttf')))
        .load();
    for (final family in ['Onest', 'GeistMono']) {
      final loader = FontLoader(family);
      for (final face in Directory('assets/fonts').listSync()) {
        final name = face.uri.pathSegments.last;
        if (!name.startsWith(family) || !name.endsWith('.ttf')) continue;
        loader.addFont(Future.value(
            ByteData.view(File(face.path).readAsBytesSync().buffer)));
      }
      await loader.load();
    }
  });

  Future<void> shoot(
    WidgetTester tester,
    String name, {
    required Set<String> watching,
    bool menu = false,
    bool full = false,
    bool light = false,
    double textScale = 1,
    Size size = const Size(1000, 640),
    Map<String, String> names = const {
      kFriendPeerId1: 'Mira',
      kFriendPeerId2: 'Juno',
    },
  }) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: [
        ...hollowTestOverrides(extra: [
          localDevicePeerIdProvider.overrideWith((_) async => null),
          voiceChannelProvider.overrideWith(() => _Room(VoiceChannelState(
                currentServerId: kServerId1,
                currentChannelId: kVoiceChannelId,
                joinedAt: DateTime.now()
                    .subtract(const Duration(minutes: 42, seconds: 17)),
                participants: const {
                  kServerId1: {
                    kVoiceChannelId: {
                      kLocalPeerId,
                      kFriendPeerId1,
                      kFriendPeerId2,
                    }
                  }
                },
                isScreenSharing: full,
                peerScreenSharing: {for (final p in watching) p: true},
                watchingScreenShares: watching,
                focusedScreenSharePeerId: kFriendPeerId1,
                focusedSourceType: 'screen',
              ))),
          if (full) ...[
            recordingProvider.overrideWith(_Recording.new),
            vcMediaRouteProvider.overrideWith(_Routes.new),
          ],
        ]),
        profileProvider.overrideWith(() => _Profiles(names)),
      ],
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          builder: (context, child) => MediaQuery(
            data: MediaQuery.of(context)
                .copyWith(textScaler: TextScaler.linear(textScale)),
            child: child!,
          ),
          home: const Scaffold(
            body: CallStage(
              source: VcCallStageSource(
                  serverId: kServerId1, channelId: kVoiceChannelId),
            ),
          ),
        ),
      ),
    ));
    await tester.pump(const Duration(milliseconds: 300));
    if (menu) {
      await tester.tap(find.byWidgetPredicate(
          (w) => w is CallToggleButton && w.label == 'Stop watching'));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
    }
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage(pixelRatio: 2);
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final file = File('$outDir$sep${name}_$mode.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data.buffer.asUint8List());
    });
    await tester.pumpWidget(const SizedBox());
  }

  const one = {kFriendPeerId1};
  const two = {kFriendPeerId2, kFriendPeerId1};
  final desktop = TargetPlatformVariant.only(TargetPlatform.windows);

  testWidgets('one share', (tester) async {
    await shoot(tester, 'one', watching: one);
    await shoot(tester, 'one_light', watching: one, light: true);
  }, variant: desktop);

  testWidgets('several shares', (tester) async {
    await shoot(tester, 'two', watching: two, menu: mode != 'before');
    await shoot(tester, 'two_light',
        watching: two, menu: mode != 'before', light: true);
  }, variant: desktop);

  testWidgets('a long name, large text', (tester) async {
    await shoot(tester, 'long_name_x2',
        watching: two,
        menu: true,
        textScale: 2,
        names: const {
          kFriendPeerId1: 'Maximiliana Konstantinopolitanska-Wisniewska',
          kFriendPeerId2: 'Juno',
        });
  }, variant: desktop, skip: mode == 'before');

  testWidgets('the fullest bar in a narrow stage', (tester) async {
    for (final scale in [1.0, 2.0]) {
      await shoot(tester, 'full_520_x${scale.toInt()}',
          watching: one,
          full: true,
          textScale: scale,
          size: const Size(520, 500));
    }
  }, variant: desktop);
}
