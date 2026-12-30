import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/dialogs/friends_manager_dialog.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_friends_tab.dart';

import '../helpers/test_app.dart';

/// tmp7 item 9: ONE before|after image of the Requests list while more
/// requests wait for room: the desktop Friends manager on top, the 375 px
/// phone tab below, before on the left. All content is invented.
///
/// Output: $HOLLOW_SHOT_DIR/friend_requests_waiting.png, else
/// build/ui_screenshots/.
class _Api implements RustLibApi {
  @override
  Future<Uint8List?> crateApiStorageGetAvatar({required String peerId}) async =>
      null;

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const _names = ['Mira', 'Juno', 'Sam', 'Ottilie Vandenberghe', 'Kit'];

String _id(int i) => '12D3KooWRequestFixturePeer00000000000000000${i}x7Qm';

class _Friends extends FriendsNotifier {
  @override
  Map<String, FriendInfo> build() => {
        for (var i = 0; i < _names.length; i++)
          _id(i): FriendInfo(
            peerId: _id(i),
            status: 'pending',
            direction: 'incoming',
            requestedAt: DateTime(2026, 11, 28, 9 - i).millisecondsSinceEpoch,
            updatedAt: 0,
          ),
      };
}

class _Profiles extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() => {
        for (var i = 0; i < _names.length; i++)
          _id(i): storage_api.UserProfile(
            peerId: _id(i),
            displayName: _names[i],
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

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('shot');
  final sep = Platform.pathSeparator;
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${sep}build${sep}ui_screenshots';

  setUpAll(() async {
    RustLib.initMock(api: _Api());
    final lucide =
        await rootBundle.load('packages/lucide_icons_flutter/assets/lucide.ttf');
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

  testWidgets('friend requests waiting, before | after', (tester) async {
    const desk = Size(600, 600);
    const phone = Size(375, 640);
    const gap = 16.0;
    tester.view.physicalSize =
        Size(desk.width * 2 + gap, desk.height + gap + phone.height);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);

    final hosts = <BuildContext>[];
    Widget panel(Size size, {required int waiting, required bool desktop}) =>
        SizedBox.fromSize(
          size: size,
          child: ProviderScope(
            overrides: hollowTestOverrides(extra: [
              friendsProvider.overrideWith(_Friends.new),
              profileProvider.overrideWith(_Profiles.new),
              waitingFriendRequestsProvider.overrideWith((_) => waiting),
            ]),
            child: MediaQuery(
              data: MediaQueryData(size: size),
              child: MaterialApp(
                debugShowCheckedModeBanner: false,
                theme: HollowThemeData.dark(),
                home: Scaffold(
                  body: desktop
                      ? Builder(builder: (context) {
                          hosts.add(context);
                          return const SizedBox.expand();
                        })
                      : const MobileFriendsTab(),
                ),
              ),
            ),
          ),
        );

    await tester.pumpWidget(RepaintBoundary(
      key: shotKey,
      child: ColoredBox(
        color: HollowThemeData.dark().scaffoldBackgroundColor,
        child: Directionality(
          textDirection: TextDirection.ltr,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Row(children: [
                panel(desk, waiting: 0, desktop: true),
                const SizedBox(width: gap),
                panel(desk, waiting: 3, desktop: true),
              ]),
              const SizedBox(height: gap),
              Row(children: [
                panel(phone, waiting: 0, desktop: false),
                SizedBox(width: desk.width - phone.width + gap),
                panel(phone, waiting: 3, desktop: false),
              ]),
            ],
          ),
        ),
      ),
    ));
    for (final host in hosts) {
      showFriendsManager(host, tab: FriendsManagerTab.requests);
    }
    for (var i = 0; i < 6; i++) {
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 60)));
      await tester.pump(const Duration(milliseconds: 100));
    }
    expect(find.text(kFriendRequestsWaitingNote), findsNWidgets(2));

    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final file = File('$outDir${sep}friend_requests_waiting.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data.buffer.asUint8List());
      debugPrint('[screenshot] wrote ${file.path}');
    });
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 2));
  });

  testWidgets('friend requests waiting, a 320 px phone', (tester) async {
    tester.view.physicalSize = const Size(320, 760);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(RepaintBoundary(
      key: shotKey,
      child: ProviderScope(
        overrides: hollowTestOverrides(extra: [
          friendsProvider.overrideWith(_Friends.new),
          profileProvider.overrideWith(_Profiles.new),
          waitingFriendRequestsProvider.overrideWith((_) => 3),
        ]),
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: HollowThemeData.dark(),
          home: const Scaffold(body: MobileFriendsTab()),
        ),
      ),
    ));
    for (var i = 0; i < 4; i++) {
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 60)));
      await tester.pump(const Duration(milliseconds: 100));
    }
    expect(tester.takeException(), isNull);
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final file = File('$outDir${sep}friend_requests_waiting_320.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data.buffer.asUint8List());
    });
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 2));
  });
}
