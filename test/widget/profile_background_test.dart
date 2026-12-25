/// A person's profile background (#187) on the surfaces that draw it.
///
/// What this pins: only opening a surface that draws the picture asks for one not held
/// here, once; the frame stands from the start, so an arrival fades in and moves
/// nothing; a picture leaves only for the next one, with no plain frame between; a
/// blocked person and reduce transparency ask for nothing; and the draft saves, clears
/// and reverts the value.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/profile_background_provider.dart';
import 'package:hollow/src/core/providers/profile_draft_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/reduce_motion.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart' show BackgroundArt;
import 'package:hollow/src/rust/api/showcase.dart' as showcase_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/animated_gif_image.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/profile_backdrop.dart';
import 'package:hollow/src/ui/components/profile_card_popup.dart';
import 'package:hollow/src/ui/dialogs/profile_dialog.dart';
import 'package:hollow/src/ui/mobile/mobile_profile_sheet.dart';
import 'package:hollow/src/ui/settings/pages/profile_page.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/shell/member_panel.dart';
import 'package:image/image.dart' as img;
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../helpers/app_fonts.dart';
import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _peer = 'peer_with_a_background_01';

/// Told apart by their widths, 32 and 48.
late final Uint8List _still;
late final Uint8List _moving;
final _hashes = ['a' * 64, 'b' * 64];
final _value = '1:${_hashes[0]}:${_hashes[1]}';

/// As wide as [_moving], in twelve frames that decode one by one.
late final Uint8List _slowMoving;

/// Another picture, 40 wide, always held here.
final _other = '1:${'e' * 64}';
late final Uint8List _otherStill;

class _Api implements RustLibApi {
  int reads = 0;
  BackgroundArt? held;

  /// Holds the answers of reads made meanwhile, each as it stood when asked.
  Completer<void>? slow;
  Object? processed = _value;

  @override
  Future<BackgroundArt?> crateApiNetworkGetProfileBackground(
      {required String value}) async {
    reads++;
    final h = value == _other
        ? BackgroundArt(still: _otherStill)
        : value.contains(_hashes[0])
            ? held
            : null;
    await slow?.future;
    if (h == null) return null;
    // As the FFI does: every call answers with bytes of its own.
    final moving = h.animation;
    return BackgroundArt(
      still: Uint8List.fromList(h.still),
      animation: moving == null ? null : Uint8List.fromList(moving),
    );
  }

  (String, List<String>)? requested;

  @override
  Future<void> crateApiNetworkRequestProfileBackground({
    required String peerId,
    required List<String> serverIds,
  }) async =>
      requested = (peerId, serverIds);

  @override
  Future<String> crateApiNetworkProcessAndStoreBackground(
      {required List<int> rawBytes}) async {
    final p = processed;
    if (p is String) return p;
    throw p!;
  }

  @override
  Future<Uint8List?> crateApiStorageGetBanner({required String peerId}) async =>
      null;

  @override
  Future<Uint8List?> crateApiStorageGetAvatar({required String peerId}) async =>
      null;

  @override
  Future<List<showcase_api.ShowcaseAsset>> crateApiShowcaseGetShowcaseAssets(
          {required String peerId}) async =>
      const [];

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Servers extends ServerListNotifier {
  final Iterable<String> ids;
  _Servers(this.ids);

  @override
  Map<String, ServerInfo> build() =>
      {for (final id in ids) id: ServerInfo(serverId: id, name: id)};
}

Future<Uint8List> _png(int width) async {
  final rec = ui.PictureRecorder();
  Canvas(rec).drawColor(const Color(0xFF336699), BlendMode.src);
  final img = await rec.endRecording().toImage(width, 20);
  final d = await img.toByteData(format: ui.ImageByteFormat.png);
  return d!.buffer.asUint8List();
}

class _Profiles extends ProfileNotifier {
  final saved = <String?>[];
  bool fail = false;

  @override
  Map<String, storage_api.UserProfile> build() =>
      {_peer: _row(_peer, _value), kLocalPeerId: _row(kLocalPeerId, '')};

  /// What every row wears in its showcase, and says.
  String board = '';
  String words = '';

  storage_api.UserProfile _row(String id, String value) =>
      storage_api.UserProfile(
        peerId: id,
        displayName: 'Someone',
        status: words,
        aboutMe: words,
        updatedAt: 0,
        twitchUsername: '',
        showcaseBoard: board,
        avatarFrame: '',
        avatarAnim: '',
        bannerAnim: '',
        supportCreds: '',
        nameColor: '',
        background: value,
      );

  /// A changed picture arrives with [id]'s profile.
  void wear(String id, String value) =>
      state = {...state, id: _row(id, value)};

  @override
  Future<void> updateMyProfile({
    required String displayName,
    String status = '',
    String aboutMe = '',
    Uint8List? avatarBytes,
    Uint8List? bannerBytes,
    String twitchUsername = '',
    String? showcaseBoard,
    List<showcase_api.ShowcaseAsset>? showcaseAssets,
    String? avatarFrame,
    String? avatarAnim,
    String? bannerAnim,
    String? supportCreds,
    String? nameColor,
    String? background,
  }) async {
    if (fail) throw StateError('no node');
    saved.add(background);
  }
}

class _Opaque extends ReduceTransparencyNotifier {
  /// Null = never read.
  final bool? on;
  _Opaque(this.on);

  @override
  Future<bool> build() async => on ?? await Completer<bool>().future;
}

void main() {
  final api = _Api();

  /// Each ask that left for Rust: whose picture, and the servers named.
  final asks = <(String, List<String>)>[];
  setUpAll(() async {
    RustLib.initMock(api: api);
    _still = await _png(32);
    _moving = await _png(48);
    _otherStill = await _png(40);
    final clip = img.Image(width: 48, height: 20);
    for (var i = 1; i < 12; i++) {
      clip.addFrame(img.Image(width: 48, height: 20)
        ..clear(img.ColorRgb8(i * 20, 0, 0)));
    }
    _slowMoving = img.encodeGif(clip);
    // Card heights are judged below.
    await loadAppFonts();
  });
  setUp(() {
    asks.clear();
    api.reads = 0;
    api.slow = null;
    api.held = BackgroundArt(still: _still, animation: _moving);
    api.processed = _value;
  });

  ProviderContainer container({
    bool blocked = false,
    bool? opaque = false,
    _Profiles? profiles,
    List<Override> extra = const [],
  }) {
    final c = ProviderContainer(
      overrides: hollowTestOverrides(extra: [
        profileProvider.overrideWith(() => profiles ?? _Profiles()),
        peerBlockedProvider(_peer).overrideWithValue(blocked),
        reduceTransparencyProvider.overrideWith(() => _Opaque(opaque)),
        requestBackgroundProvider.overrideWithValue(
          ({required peerId, required serverIds}) async =>
              asks.add((peerId, serverIds)),
        ),
        ...extra,
      ]),
    );
    addTearDown(c.dispose);
    return c;
  }

  /// A page with a button that opens the card or the full profile.
  Future<void> page(WidgetTester t, ProviderContainer c,
      {bool full = false,
      String? serverId,
      Offset anchor = const Offset(20, 20)}) async {
    t.view.physicalSize = const Size(1200, 900);
    t.view.devicePixelRatio = 1;
    addTearDown(t.view.reset);
    await t.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Consumer(
            builder: (context, ref, _) {
              // As the app's shell does, long before a card opens.
              ref.watch(reduceTransparencyProvider);
              return TextButton(
                onPressed: () => full
                    ? unawaited(showProfileDialog(context,
                        peerId: _peer, serverId: serverId))
                    : showProfileCardPopup(
                        context: context,
                        ref: ref,
                        peerId: _peer,
                        serverId: serverId,
                        anchorOf: () => anchor,
                      ),
                child: const Text('open'),
              );
            },
          ),
        ),
      ),
    ));
  }

  /// Lets reads, asks and image decodes finish; [ms] is what the clock moves in all.
  Future<void> settle(WidgetTester t, {int ms = 0}) async {
    for (var i = 0; i < 5; i++) {
      await t.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 20)));
      await t.pump(Duration(milliseconds: ms ~/ 5));
    }
  }

  Future<void> open(WidgetTester t, ProviderContainer c,
      {bool full = false,
      String? serverId,
      Offset anchor = const Offset(20, 20)}) async {
    await page(t, c, full: full, serverId: serverId, anchor: anchor);
    await t.tap(find.text('open'));
    await t.pump();
    await settle(t, ms: 400);
  }

  Future<void> close(WidgetTester t) async {
    Navigator.of(t.element(find.byType(ProfileBackdropFill))).pop();
    await t.pumpAndSettle();
    expect(find.byType(ProfileBackdropFill), findsNothing);
  }

  /// Ends the test's surfaces, or their pause timers outlive it.
  Future<void> end(WidgetTester t) async {
    await t.pumpWidget(const SizedBox.shrink());
    await settle(t);
  }

  final picture = find.byType(ProfileBackgroundPicture);
  final gifs = find.byType(AnimatedGifImage);

  /// The pictures drawn behind the card, by what they are.
  List<String> shown(WidgetTester t) => [
        for (final w in t.widgetList<RawImage>(
            find.descendant(of: picture, matching: find.byType(RawImage))))
          switch (w.image!.width) {
            32 => 'still',
            48 => 'animation',
            final other => '$other',
          },
      ];

  double opacity(WidgetTester t) => t
      .widget<FadeTransition>(
          find.descendant(of: picture, matching: find.byType(FadeTransition)))
      .opacity
      .value;

  /// One picture gives way to another with no plain frame between them, wherever a
  /// background is drawn.
  Future<void> everyFrameHasAPicture(WidgetTester t) async {
    for (var i = 0; i < 40; i++) {
      await t.pump();
      for (final drawn in picture.evaluate().toList()) {
        final here = find.byElementPredicate((e) => e == drawn);
        expect(find.descendant(of: here, matching: find.byType(RawImage)),
            findsWidgets,
            reason: 'plain in frame $i');
        expect(
            t
                .widget<FadeTransition>(find.descendant(
                    of: here, matching: find.byType(FadeTransition)))
                .opacity
                .value,
            1);
      }
      expect(picture, findsWidgets);
      await t.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 5)));
    }
  }

  Size frame(WidgetTester t) => t.getSize(find.byType(ProfileBackdropFill));

  void arrive(ProviderContainer c, String hash) =>
      c.read(openBackgroundsProvider).onAssetsReceived([hash]);

  final desktop = TargetPlatformVariant.only(TargetPlatform.windows);

  for (final full in [false, true]) {
    final what = full ? 'dialog' : 'card';
    testWidgets('a $what asks its owner once, on opening and not before',
        (t) async {
      api.held = null;
      final c = container();
      await page(t, c, full: full);
      // What a list or a chat reads of a person.
      c.read(savedBackgroundProvider(_peer));
      await settle(t);
      expect(asks, isEmpty);
      await t.tap(find.text('open'));
      await t.pump();
      final standing = frame(t);
      await settle(t, ms: 2000);
      expect(asks.map((a) => a.$1), [_peer]);
      expect(shown(t), isEmpty);
      expect(frame(t), standing);
      expect(ProfileBackdrop.on(t.element(find.text('Someone'))), isTrue,
          reason: 'the frame stands from the profile alone');
      await end(t);
    }, variant: desktop);

    testWidgets('a picture already here shows at once in the $what', (t) async {
      final c = container();
      await open(t, c, full: full);
      expect(shown(t), ['animation']);
      expect(opacity(t), 1);
      expect(asks, isEmpty);
      await end(t);
    }, variant: desktop);
  }

  testWidgets('the still fades in, then gives way to its animation', (t) async {
    api.held = null;
    final c = container();
    await open(t, c);
    final standing = frame(t);

    arrive(c, 'f' * 64);
    await settle(t);
    expect(asks, hasLength(1), reason: 'somebody else\'s picture');

    api.held = BackgroundArt(still: _still);
    arrive(c, _hashes[0]);
    await settle(t);
    expect(shown(t), ['still']);
    expect(opacity(t), 0);
    await t.pump(const Duration(milliseconds: 60));
    expect(opacity(t), inExclusiveRange(0, 1));
    await t.pump(const Duration(milliseconds: 300));
    expect(opacity(t), 1);
    expect(frame(t), standing, reason: 'nothing moves when it lands');
    expect(asks, hasLength(2), reason: 'the animation is still missing');

    // Bytes held before are the same object after, or they would decode again.
    List<State> decoded() =>
        t.stateList(find.descendant(of: picture, matching: gifs)).toList();
    final still = decoded().single;
    api.held = BackgroundArt(still: _still, animation: _slowMoving);
    arrive(c, _hashes[1]);
    await t.pump();
    await t.pump();
    expect(decoded(), [same(still), anything], reason: 'and the animation');
    await everyFrameHasAPicture(t);
    expect(shown(t), ['animation']);
    expect(asks, hasLength(2));

    // One arrival can be told twice.
    final playing = decoded().single;
    arrive(c, _hashes[1]);
    await everyFrameHasAPicture(t);
    expect(shown(t), ['animation']);
    expect(decoded(), [same(playing)]);
    await end(t);
  }, variant: desktop);

  testWidgets('the still stands in for its animation, and one ready too late '
      'stays away', (t) async {
    await t.pumpWidget(Directionality(
      textDirection: TextDirection.ltr,
      child: ProfileBackgroundPicture(ProfileBackground(
          BackgroundArt(still: _still, animation: _moving))),
    ));
    List<AnimatedGifImage> drawn() =>
        t.widgetList<AnimatedGifImage>(gifs).toList();
    final both = drawn();
    expect(both.map((g) => g.bytes), [same(_still), same(_moving)]);
    // Both in one frame, the still last.
    both[1].onReady!();
    both[0].onReady!();
    await t.pump();
    expect(drawn().map((g) => g.bytes), [same(_moving)]);
    await end(t);
  });

  for (final (ms, fades) in [(60, false), (140, true), (1000, true)]) {
    testWidgets('a stored picture read in $ms ms ${fades ? 'fades in' : 'is just there'}',
        (t) async {
      final slow = api.slow = Completer();
      final c = container();
      await page(t, c);
      await t.tap(find.text('open'));
      await t.pump();
      await t.pump(Duration(milliseconds: ms));
      expect(shown(t), isEmpty);
      slow.complete();
      await settle(t);
      expect(shown(t), isNotEmpty);
      expect(opacity(t), fades ? lessThan(1) : 1);
      await t.pump(const Duration(milliseconds: 300));
      expect(opacity(t), 1);
      expect(asks, isEmpty);
      await end(t);
    }, variant: desktop);
  }

  testWidgets('a card opened from the member list keeps clear of the panel',
      (t) async {
    t.view.physicalSize = const Size(1200, 900);
    t.view.devicePixelRatio = 1;
    addTearDown(t.view.reset);
    final profiles = _Profiles();
    final c = container(profiles: profiles, extra: [
      selectedServerProvider.overrideWith((_) => 'one'),
      serverMembersProvider('one').overrideWith((_) async => [
            const crdt_api.MemberFfi(
              peerId: _peer,
              displayName: 'Someone',
              role: 'member',
              nickname: '',
              twitchUsername: '',
              labels: [],
            ),
          ]),
    ])
      ..read(profileProvider);
    await t.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Consumer(builder: (context, ref, _) {
            ref.watch(reduceTransparencyProvider);
            return const Row(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [Spacer(), MemberPanel()],
            );
          }),
        ),
      ),
    ));
    await settle(t);
    final panel = t.getRect(find.byType(MemberPanel)).left;
    Future<double> gap(String value) async {
      profiles.wear(_peer, value);
      await settle(t);
      await t.tap(find.text('Someone'));
      await settle(t, ms: 400);
      final right = t.getRect(find.byType(ProfileBackdropFill)).right;
      await close(t);
      return panel - right;
    }

    final plain = await gap('');
    expect(plain, greaterThan(0));
    expect(await gap(_value), plain);
    await end(t);
  }, variant: desktop);

  for (final text in [1.0, 1.5, 2.0]) {
    testWidgets('a card opened low keeps its Message button on screen, text $text',
        (t) async {
      t.platformDispatcher.textScaleFactorTestValue = text;
      addTearDown(t.platformDispatcher.clearTextScaleFactorTestValue);
      final profiles = _Profiles()
        ..words = 'I draw frames and banners at night, and there is always tea. ' * 5
        ..board = jsonEncode({
          'v': 1,
          'left': [
            {
              't': 'text',
              'd': {'title': 'One', 'body': 'Words'},
            },
          ],
        });
      final c = container(profiles: profiles);
      for (var y = 300.0; y <= 880; y += 20) {
        await open(t, c, anchor: Offset(20, y));
        final card = t.getRect(find.byType(ProfileBackdropFill));
        expect(card.height, greaterThan(400), reason: 'taller than the old guess');
        expect(card.bottom, lessThanOrEqualTo(900), reason: 'opened at $y');
        expect(card.top, greaterThanOrEqualTo(0), reason: 'opened at $y');
        await close(t);
      }
      await end(t);
    }, variant: desktop);
  }

  testWidgets('a picture that lands after closing is there on the next open',
      (t) async {
    api.held = null;
    final c = container();
    await open(t, c);
    await close(t);
    api.held = BackgroundArt(still: _still, animation: _moving);
    arrive(c, _hashes[0]);
    await settle(t);
    expect(asks, hasLength(1), reason: 'closing drops the wish');
    await t.tap(find.text('open'));
    await t.pump();
    await settle(t);
    expect(shown(t), ['animation']);
    expect(opacity(t), 1, reason: 'held before, so it does not fade');
    await end(t);
  }, variant: desktop);

  testWidgets('a read that ends after closing asks nobody', (t) async {
    api.held = null;
    api.slow = Completer();
    final c = container();
    await open(t, c);
    expect(api.reads, 1);
    await close(t);
    api.slow!.complete();
    await settle(t);
    expect(asks, isEmpty);
    await end(t);
  }, variant: desktop);

  testWidgets('a slow read never puts back what a later one replaced',
      (t) async {
    api.held = null;
    final c = container();
    await open(t, c);
    // Asked while only the still was here, answered last.
    api.held = BackgroundArt(still: _still);
    final slow = api.slow = Completer();
    arrive(c, _hashes[0]);
    await settle(t);
    api.slow = null;
    api.held = BackgroundArt(still: _still, animation: _moving);
    arrive(c, _hashes[1]);
    await settle(t);
    expect(shown(t), ['animation']);
    slow.complete();
    await settle(t);
    expect(shown(t), ['animation']);
    expect(asks, hasLength(1));
    await end(t);
  }, variant: desktop);

  testWidgets('nobody answers: the plain frame stays, and the next open asks '
      'again', (t) async {
    api.held = null;
    final c = container();
    await open(t, c);
    final standing = frame(t);
    await settle(t, ms: 60000);
    expect(asks, hasLength(1));
    expect(frame(t), standing);
    expect(ProfileBackdrop.on(t.element(find.text('Someone'))), isTrue);
    await close(t);
    await t.tap(find.text('open'));
    await settle(t, ms: 400);
    expect(asks, hasLength(2));
    await end(t);
  }, variant: desktop);

  testWidgets('a picture evicted after it was shown is asked for again',
      (t) async {
    api.held = null;
    final c = container();
    await open(t, c);
    api.held = BackgroundArt(still: _still, animation: _moving);
    arrive(c, _hashes[0]);
    await settle(t);
    await close(t);
    expect(asks, hasLength(1));
    api.held = null;
    await t.tap(find.text('open'));
    await settle(t, ms: 400);
    expect(asks, hasLength(2));
    await end(t);
  }, variant: desktop);

  testWidgets('a still on its own asks for nothing more', (t) async {
    api.held = null;
    final profiles = _Profiles();
    final c = container(profiles: profiles)..read(profileProvider);
    profiles.wear(_peer, '1:${_hashes[0]}');
    await open(t, c);
    expect(asks, hasLength(1));
    api.held = BackgroundArt(still: _still);
    arrive(c, _hashes[0]);
    await settle(t);
    expect(shown(t), ['still']);
    expect(asks, hasLength(1));
    await end(t);
  }, variant: desktop);

  testWidgets('a picture changed while the card is open is asked for, and one '
      'changed after closing is not', (t) async {
    api.held = null;
    final profiles = _Profiles();
    final c = container(profiles: profiles);
    await open(t, c);
    profiles.wear(_peer, '1:${'c' * 64}');
    await settle(t);
    expect(asks, hasLength(2));
    await close(t);
    profiles.wear(_peer, '1:${'d' * 64}');
    await settle(t);
    expect(asks, hasLength(2));
    await end(t);
  }, variant: desktop);

  testWidgets('names the server it was opened in first, then the others',
      (t) async {
    api.held = null;
    Future<List<String>> servers({String? opened}) async {
      asks.clear();
      final c = container(extra: [
        serverListProvider.overrideWith(() => _Servers(['one', 'two', 'three'])),
      ]);
      await open(t, c, serverId: opened);
      await end(t);
      c.dispose();
      return asks.single.$2;
    }

    expect(await servers(opened: 'two'), ['two', 'one', 'three']);
    expect(await servers(), ['one', 'two', 'three']);
  }, variant: desktop);

  test('an arrival reaches the open surfaces', () {
    expect(
      File('lib/src/core/providers/event_provider.dart').readAsStringSync(),
      contains('ref.read(openBackgroundsProvider).onAssetsReceived(hashes);'),
    );
  });

  group('the frame', () {
    final board = jsonEncode({
      'v': 1,
      'left': [
        {
          't': 'text',
          'd': {'title': 'One', 'body': 'Words'},
        },
      ],
      'right': [
        {
          't': 'game_shelf',
          'd': {
            'label': 'Shelf',
            'games': [
              for (var i = 0; i < 4; i++) {'name': 'Game $i'},
            ],
          },
        },
      ],
    });

    ProviderContainer wearing(String value) {
      final profiles = _Profiles()..board = board;
      final c = container(profiles: profiles)..read(profileProvider);
      profiles.wear(_peer, value);
      return c;
    }

    testWidgets('the card grows by its frame, so its text keeps its width',
        (t) async {
      Future<(double, double)> widths(String value) async {
        await open(t, wearing(value));
        final all = (
          frame(t).width,
          t.getSize(find.widgetWithText(HollowButton, 'View showcase')).width,
        );
        await end(t);
        return all;
      }

      final (plain, text) = await widths('');
      final (framed, textFramed) = await widths(_value);
      expect(framed, plain + 24);
      expect(textFramed, text);
    }, variant: desktop);

    testWidgets('every showcase block stands on a solid panel, and none without '
        'a background', (t) async {
      await open(t, wearing(''), full: true);
      expect(find.byType(ProfilePanel), findsNothing);
      await end(t);
      await open(t, wearing(_value), full: true);
      final overlay =
          HollowTheme.of(t.element(find.text('Someone'))).overlay;
      expect(overlay.a, 1);
      for (final text in ['Words', 'Shelf']) {
        final panel = find.ancestor(
            of: find.text(text, findRichText: true),
            matching: find.byType(ProfilePanel));
        expect(panel, findsOneWidget, reason: text);
        final box = t.widget<Container>(
            find.descendant(of: panel, matching: find.byType(Container)).first);
        expect((box.decoration! as BoxDecoration).color, overlay);
        expect((box.foregroundDecoration! as BoxDecoration).border, isNotNull);
      }
      await end(t);
    }, variant: desktop);

    testWidgets('a button over the open picture is solid', (t) async {
      await open(t, wearing(_value));
      final expand = t.widget<HollowIconButton>(find.ancestor(
          of: find.byIcon(LucideIcons.maximize2),
          matching: find.byType(HollowIconButton)));
      expect(expand.onMedia, isFalse);
      final hollow = HollowTheme.of(t.element(find.text('Someone')));
      expect(expand.fill, hollow.overlay);
      // Or it melts into a picture of its own colour.
      expect(expand.border, Border.all(color: hollow.border));
      expect(t.getSize(find.byWidget(expand)), const Size.square(32));
      await end(t);
    }, variant: desktop);

    for (final width in [320.0, 375.0]) {
      testWidgets('a shelf keeps its four covers in a row at $width wide',
          (t) async {
        t.view.physicalSize = Size(width, 700);
        t.view.devicePixelRatio = 1;
        addTearDown(t.view.reset);
        await t.pumpWidget(UncontrolledProviderScope(
          container: wearing(_value),
          child: MaterialApp(
            theme: HollowThemeData.dark(),
            home: const Scaffold(body: MobileProfileSheet(peerId: _peer)),
          ),
        ));
        await settle(t, ms: 100);
        final tops = {
          for (var i = 0; i < 4; i++) t.getTopLeft(find.text('Game $i')).dy,
        };
        expect(tops, hasLength(1));
        expect(t.takeException(), isNull);
        await end(t);
      }, variant: TargetPlatformVariant.only(TargetPlatform.android));
    }
  });

  test('the ask reaches Rust', () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    await c.read(requestBackgroundProvider)(peerId: _peer, serverIds: ['one']);
    expect(api.requested?.$1, _peer);
    expect(api.requested?.$2, ['one']);
  });

  for (final (why, blocked, opaque) in [
    ('a blocked person', true, false),
    ('reduce transparency', false, true),
    ('a reduce transparency setting not read yet', false, null),
  ]) {
    testWidgets('$why shows none and asks for none', (t) async {
      api.held = null;
      await open(t, container(blocked: blocked, opaque: opaque));
      expect(ProfileBackdrop.on(t.element(find.text('Someone'))), isFalse);
      expect(picture, findsNothing);
      expect(api.reads, 0);
      expect(asks, isEmpty);
      await end(t);
    }, variant: desktop);
  }

  testWidgets('reduce motion shows the still, without a fade', (t) async {
    final motion = ReduceMotionController.instance.effective;
    addTearDown(() => motion.value = false);
    motion.value = true;
    api.held = null;
    final c = container();
    await open(t, c);
    api.held = BackgroundArt(still: _still, animation: _moving);
    arrive(c, _hashes[0]);
    await settle(t);
    await t.pump();
    expect(shown(t), ['still']);
    expect(opacity(t), 1);
    motion.value = false;
    await settle(t);
    expect(shown(t), ['animation']);
    motion.value = true;
    await everyFrameHasAPicture(t);
    expect(shown(t), ['still']);
    motion.value = false;
    await everyFrameHasAPicture(t);
    expect(shown(t), ['animation']);
    await end(t);
  }, variant: desktop);

  test('only the surfaces that draw the picture ask for it', () {
    final names = RegExp('profileBackgroundProvider|ProfileBackdropScope');
    final users = [
      for (final f in Directory('lib/src').listSync(recursive: true))
        if (f is File &&
            f.path.endsWith('.dart') &&
            names.hasMatch(f.readAsStringSync()))
          f.uri.pathSegments.last,
    ]..sort();
    expect(users, [
      'mobile_profile_sheet.dart',
      'profile_backdrop.dart',
      'profile_background_provider.dart',
      'profile_card_popup.dart',
      'profile_dialog.dart',
      'profile_page.dart',
      'profile_section.dart',
      'showcase_editor.dart',
    ]);
  });

  testWidgets('between two picks, and after Save, the settings never go plain '
      'and never show the old picture again', (t) async {
    t.view.physicalSize = const Size(1000, 1400);
    t.view.devicePixelRatio = 1;
    addTearDown(t.view.reset);
    final profiles = _Profiles();
    final c = container(profiles: profiles)..read(profileProvider);
    profiles.wear(kLocalPeerId, _value);
    await t.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: const Scaffold(
          body: SettingsDensity(
            touch: false,
            child: SingleChildScrollView(child: ProfileSettingsPage()),
          ),
        ),
      ),
    ));
    await settle(t, ms: 500);
    expect(shown(t), ['animation', 'animation'], reason: 'the row, the preview');

    final draft = c.read(profileDraftProvider.notifier);
    api.processed = _other;
    draft.stageBackground(Uint8List(4));
    await everyFrameHasAPicture(t);
    expect(shown(t), ['40', '40']);

    // The node writes the profile later, and says so then.
    unawaited(draft.save());
    for (var i = 0; i < 10; i++) {
      await t.pump();
      expect(shown(t), ['40', '40']);
    }
    expect(profiles.saved, [_other]);
    expect(c.read(profileDraftProvider).effectiveBackground, isNull);
    await end(t);
  }, variant: desktop);

  group('the draft', () {
    test('saves a new background and is clean after', () async {
      final profiles = _Profiles();
      final c = container(profiles: profiles);
      final draft = c.read(profileDraftProvider.notifier);
      draft.stageBackground(Uint8List(4));
      expect(c.read(profileDraftProvider).backgroundBusy, isTrue);
      // A Save tapped while the picture is being made waits for it.
      await draft.save();
      expect(profiles.saved, [_value]);
      expect(c.read(profileDraftProvider).dirty, isFalse);
      expect(c.read(profileDraftProvider).effectiveBackground, isNull);
      expect(c.read(savedBackgroundProvider(kLocalPeerId)), _value);
    });

    test('clears with an empty value, and leaves an untouched one alone',
        () async {
      final profiles = _Profiles();
      final c = container(profiles: profiles);
      final draft = c.read(profileDraftProvider.notifier);
      draft.clearBackground();
      expect(c.read(profileDraftProvider).effectiveBackground, '');
      profiles.wear(kLocalPeerId, _value);
      await draft.save();
      expect(c.read(savedBackgroundProvider(kLocalPeerId)), '');
      draft.status.text = 'x';
      await draft.save();
      expect(profiles.saved, ['', null]);
    });

    test('a clear or a reset beats a picture still being made', () async {
      final c = container();
      final draft = c.read(profileDraftProvider.notifier);
      draft.stageBackground(Uint8List(4));
      draft.clearBackground();
      await Future<void>.delayed(Duration.zero);
      expect(c.read(profileDraftProvider).effectiveBackground, '');
      draft.stageBackground(Uint8List(4));
      draft.reset();
      await Future<void>.delayed(Duration.zero);
      expect(c.read(profileDraftProvider).effectiveBackground, isNull);
      expect(c.read(profileDraftProvider).dirty, isFalse);
    });

    test('a failed save keeps the pick', () async {
      final profiles = _Profiles()..fail = true;
      final c = container(profiles: profiles);
      final draft = c.read(profileDraftProvider.notifier);
      draft.stageBackground(Uint8List(4));
      await expectLater(draft.save(), throwsStateError);
      expect(c.read(profileDraftProvider).effectiveBackground, _value);
      expect(c.read(profileDraftProvider).dirty, isTrue);
    });
  });
}
