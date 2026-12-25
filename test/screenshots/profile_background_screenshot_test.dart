import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/avatar_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart'
    show OnlineIdentitiesNotifier, onlineIdentitiesProvider;
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/support_marks_provider.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart' show BackgroundArt; // bg
import 'package:hollow/src/rust/api/showcase.dart' as showcase_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/corner_shape.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/dm_profile_panel.dart';
import 'package:hollow/src/ui/components/hollow_scroll_behavior.dart';
import 'package:hollow/src/ui/components/profile_card_popup.dart';
import 'package:hollow/src/ui/dialogs/profile_dialog.dart';
import 'package:hollow/src/ui/mobile/mobile_profile_sheet.dart';
import 'package:hollow/src/ui/dialogs/showcase_editor.dart';
import 'package:hollow/src/ui/settings/pages/profile_page.dart';
import 'package:hollow/src/ui/settings/profile_section.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

import '../helpers/app_fonts.dart';
import '../helpers/test_app.dart';

/// Every profile surface with a background picture (#187): none, a calm one and one
/// made to break it. The `plain` group writes each surface WITHOUT one to its own file:
/// run on two trees and compared byte for byte, it shows the feature changes nothing for
/// people who have none.
///
/// Output: $HOLLOW_SHOT_DIR, else build/ui_screenshots/profile_background. The lines
/// marked `bg` are what a tree without the feature has to drop.
final _desktop = TargetPlatformVariant.only(TargetPlatform.windows);
final _phone = TargetPlatformVariant.only(TargetPlatform.android);

final _dir = Platform.environment['HOLLOW_SHOT_DIR'] ??
    '${Directory.current.path}/build/ui_screenshots/profile_background';
final _shotKey = GlobalKey();

const _me = 'me_peer_aaaaaaaaaaaaaaaa';
const _mira = 'peer_mira_both_000000001';
const _bare = 'peer_mira_bare_000000002';

final _calm = '1:${_h('c')}';
final _hard = '1:${_h('d')}';

/// One this device does not hold yet.
final _waiting = '1:${_h('e')}';
const _states = ['No background', 'Calm picture', 'Hard picture'];
List<String> get _bgs => ['', _calm, _hard];

/// The background everyone in the fixture wears.
String _bg = '';

/// A wide artwork on the boards: null = none, true = above them.
bool? _wide;

void main() {
  setUpAll(() async {
    final api = _Api();
    RustLib.initMock(api: api);
    await loadAppFonts();
    final simple = FontLoader('SimpleIcons');
    for (final f in Directory('assets/fonts').listSync()) {
      if (f.uri.pathSegments.last.startsWith('SimpleIcons')) {
        final b = File(f.path).readAsBytesSync();
        simple.addFont(Future.value(ByteData.view(b.buffer)));
      }
    }
    await simple.load();
    await _Art.build();
    api.assets = [
      for (final e in _Art.assets.entries)
        showcase_api.ShowcaseAsset(hash: e.key, bytes: e.value),
    ];
    Directory(_dir).createSync(recursive: true);
  });

  Future<void> settle(WidgetTester t) async {
    for (var i = 0; i < 6; i++) {
      await t.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 110)));
      await t.pump(const Duration(milliseconds: 100));
    }
  }

  Future<ui.Image> shoot(
    WidgetTester t, {
    required Size size,
    String bg = '',
    bool light = false,
    double scroll = 0,
    double textScale = 1,
    AvatarShape shape = AvatarShape.soft,
    void Function(BuildContext, WidgetRef)? open,
    Widget? home,
  }) async {
    _bg = bg;
    t.view.physicalSize = size;
    t.view.devicePixelRatio = 1;
    addTearDown(t.view.reset);
    // The boundary's GlobalKey would carry the last shot's open routes along.
    await t.pumpWidget(const SizedBox.shrink());
    late BuildContext ctx;
    late WidgetRef wref;
    var theme = light ? HollowThemeData.light() : HollowThemeData.dark();
    theme = theme.copyWith(extensions: [
      for (final e in theme.extensions.values)
        e is HollowTheme ? e.copyWith(avatarShape: shape) : e,
    ]);
    await t.pumpWidget(ProviderScope(
      key: UniqueKey(),
      overrides: hollowTestOverrides(extra: _overrides()),
      child: RepaintBoundary(
        key: _shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          scrollBehavior: const HollowScrollBehavior(),
          theme: theme,
          builder: (c, child) => MediaQuery(
            data: MediaQuery.of(c)
                .copyWith(textScaler: TextScaler.linear(textScale)),
            child: child!,
          ),
          home: Scaffold(
            body: Consumer(builder: (c, r, _) {
              ctx = c;
              wref = r;
              return home ?? const SizedBox.expand();
            }),
          ),
        ),
      ),
    ));
    await t.pump();
    open?.call(ctx, wref);
    await t.pump();
    await settle(t);
    if (scroll > 0) {
      await t.drag(find.byType(SingleChildScrollView).last, Offset(0, -scroll));
      await t.pump();
      await settle(t);
    }
    expect(t.takeException(), isNull);
    final b = t.renderObject<RenderRepaintBoundary>(find.byKey(_shotKey));
    return (await t.runAsync(() => b.toImage()))!;
  }

  /// Rows of shots under one line of look names, on a neutral ground.
  Future<void> sheet(WidgetTester t, String name, List<List<ui.Image>> rows,
      {List<String> labels = _states, int? wrap}) async {
    await t.runAsync(() async {
      const gap = 20.0, head = 44.0;
      final cells = <(ui.Image, String, double, double)>[];
      var y = gap;
      var maxX = 0.0;
      for (final row in rows) {
        for (var s = 0; s < row.length; s += wrap ?? row.length) {
          final part = row.sublist(
              s, math.min(row.length, s + (wrap ?? row.length)));
          var x = gap, h = 0.0;
          for (var i = 0; i < part.length; i++) {
            cells.add((part[i], labels[s + i],
                x, y));
            x += part[i].width + gap;
            h = math.max(h, part[i].height.toDouble());
          }
          maxX = math.max(maxX, x);
          y += h + head + gap;
        }
      }
      final rec = ui.PictureRecorder();
      final c = Canvas(rec);
      c.drawRect(Rect.fromLTWH(0, 0, maxX, y),
          Paint()..color = const Color(0xFF3A3D44));
      for (final (img, label, x, cy) in cells) {
        final p = TextPainter(
            text: TextSpan(
                text: label,
                style: const TextStyle(
                    fontFamily: 'Onest',
                    fontSize: 18,
                    fontWeight: FontWeight.w600,
                    color: Color(0xFFFFFFFF))),
            maxLines: 1,
            ellipsis: '…',
            textDirection: TextDirection.ltr)
          ..layout(maxWidth: img.width.toDouble());
        p.paint(c, Offset(x, cy + 8));
        c.drawImage(img, Offset(x, cy + head), Paint());
      }
      final out = await rec.endRecording().toImage(maxX.ceil(), y.ceil());
      final d = await out.toByteData(format: ui.ImageByteFormat.png);
      File('$_dir/$name.png').writeAsBytesSync(d!.buffer.asUint8List());
    });
  }

  void Function(BuildContext, WidgetRef) popup(String peer) =>
      (c, r) => showProfileCardPopup(
            context: c,
            ref: r,
            peerId: peer,
            role: 'admin',
            labels: _labels,
            anchorOf: () => const Offset(20, 16),
          );
  void Function(BuildContext, WidgetRef) dialog(String peer) =>
      (c, _) => unawaited(
          showProfileDialog(c, peerId: peer, role: 'admin', labels: _labels));
  void Function(BuildContext, WidgetRef) phoneSheet(String peer) =>
      (c, _) => showMobileProfileSheet(c,
          peerId: peer, role: 'admin', labels: _labels);
  void editor(BuildContext c, WidgetRef _) => showShowcaseEditorDialog(c);
  Widget settings({bool touch = false}) => SettingsDensity(
        touch: touch,
        child: const SingleChildScrollView(
          padding: EdgeInsets.all(16),
          child: ProfileSettingsPage(),
        ),
      );
  Widget panel(String peer) => Align(
        alignment: Alignment.centerRight,
        child: DmProfilePanel(peerId: peer, maxWidth: 280),
      );
  const preview = Center(
    child: SizedBox(
      width: ProfilePreviewCard.width,
      child: ProfilePreviewCard(peerId: _me),
    ),
  );

  setUp(() {
    _wide = null;
    _meBare = false;
  });

  Future<void> plain(WidgetTester t, String name, ui.Image image) =>
      t.runAsync(() async {
        final d = await image.toByteData(format: ui.ImageByteFormat.png);
        File('$_dir/plain_$name.png').writeAsBytesSync(d!.buffer.asUint8List());
      });

  testWidgets('plain desktop', (t) async {
    for (final light in [false, true]) {
      final mode = light ? 'light' : 'dark';
      for (final peer in [_mira, _bare, _me]) {
        final who = '${peer.substring(0, 14)}_$mode';
        await plain(t, 'popup_$who',
            await shoot(t, size: const Size(364, 560), light: light, open: popup(peer)));
        await plain(t, 'dialog_$who',
            await shoot(t, size: const Size(1240, 680), light: light, open: dialog(peer)));
        await plain(t, 'stacked_$who',
            await shoot(t, size: const Size(700, 900), light: light, open: dialog(peer)));
        await plain(t, 'panel_$who',
            await shoot(t, size: const Size(380, 760), light: light, home: panel(peer)));
      }
      for (final bare in [false, true]) {
        _meBare = bare;
        await plain(t, 'preview_${bare}_$mode',
            await shoot(t, size: const Size(300, 340), light: light, home: preview));
      }
      _meBare = false;
      for (final top in [true, false]) {
        _wide = top;
        await plain(t, 'wide_${top}_$mode',
            await shoot(t, size: const Size(1240, 900), light: light, open: dialog(_mira)));
        await plain(t, 'editor_${top}_$mode',
            await shoot(t, size: const Size(1440, 900), light: light, open: editor));
      }
      _wide = null;
      await plain(t, 'editor_narrow_$mode',
          await shoot(t, size: const Size(700, 800), light: light, open: editor));
    }
  }, variant: _desktop);

  testWidgets('plain phone', (t) async {
    for (final (w, h) in [(390.0, 844.0), (375.0, 667.0), (320.0, 568.0)]) {
      for (final scale in [1.0, 2.0]) {
        for (final peer in [_mira, _bare]) {
          for (final scroll in [0.0, 500.0]) {
            await plain(
                t,
                'sheet_${w.toInt()}_${scale}_${peer.substring(0, 14)}_${scroll.toInt()}',
                await shoot(t,
                    size: Size(w, h),
                    textScale: scale,
                    scroll: scroll,
                    open: phoneSheet(peer)));
          }
        }
      }
    }
  }, variant: _phone);

  // bg {
  for (final light in [false, true]) {
    final mode = light ? 'light' : 'dark';
    testWidgets('1 popup $mode', (t) async {
      await sheet(t, '1_popup_$mode', [
        for (final peer in [_mira, _bare, _me])
          [
            for (final bg in _bgs)
              await shoot(t,
                  size: const Size(364, 560), bg: bg, light: light, open: popup(peer)),
          ],
      ]);
    }, variant: _desktop);

    testWidgets('2 dialog $mode', (t) async {
      await sheet(t, '2_dialog_$mode', [
        for (final peer in [_mira, _bare])
          [
            for (final bg in _bgs)
              await shoot(t,
                  size: const Size(1240, 680), bg: bg, light: light, open: dialog(peer)),
          ],
      ]);
    }, variant: _desktop);

    testWidgets('3 phone $mode', (t) async {
      await sheet(t, '3_phone_$mode', [
        for (final (peer, scroll) in [(_mira, 0.0), (_mira, 560.0), (_bare, 0.0)])
          [
            for (final bg in _bgs)
              await shoot(t,
                  size: const Size(390, 844),
                  bg: bg,
                  light: light,
                  scroll: scroll,
                  open: phoneSheet(peer)),
          ],
      ]);
    }, variant: _phone);

    testWidgets('4 settings $mode', (t) async {
      await sheet(t, '4_settings_$mode', [
        [
          for (final bg in _bgs)
            await shoot(t,
                size: const Size(860, 760), bg: bg, light: light, home: settings()),
        ],
      ]);
    }, variant: _desktop);

    testWidgets('5 phone settings $mode', (t) async {
      await sheet(t, '5_phone_settings_$mode', [
        [
          for (final bg in _bgs)
            await shoot(t,
                size: const Size(375, 900),
                bg: bg,
                light: light,
                home: settings(touch: true)),
        ],
      ]);
    }, variant: _phone);
  }

  testWidgets('6 phone widths and text', (t) async {
    await sheet(t, '6_phone_narrow_large_text', labels: [
      '375 wide',
      '375, scrolled',
      '320 wide',
      '320, scrolled',
      '375, text 1.5',
      '375, text 1.5, scrolled',
      '320, text 2.0',
      '320, text 2.0, scrolled',
    ], [
      [
        for (final (w, h, scale) in [
          (375.0, 667.0, 1.0),
          (320.0, 667.0, 1.0),
          (375.0, 667.0, 1.5),
          (320.0, 667.0, 2.0),
        ])
          for (final scroll in [0.0, scale > 1 ? 1200.0 : 900.0])
            await shoot(t,
                size: Size(w, h),
                bg: _hard,
                textScale: scale,
                scroll: scroll,
                open: phoneSheet(_mira)),
      ],
    ]);
  }, variant: _phone);

  testWidgets('7 wide art, stacked dialog, editor', (t) async {
    final shots = <ui.Image>[];
    for (final top in [true, false]) {
      _wide = top;
      shots.add(await shoot(t,
          size: const Size(1240, 900), bg: _hard, open: dialog(_mira)));
    }
    _wide = true;
    shots.add(await shoot(t,
        size: const Size(1440, 900), bg: _calm, open: editor));
    _wide = null;
    shots.add(await shoot(t,
        size: const Size(1440, 900), bg: _hard, light: true, open: editor));
    shots.add(await shoot(t,
        size: const Size(700, 800), bg: _hard, open: editor));
    shots.add(await shoot(t,
        size: const Size(700, 900), bg: _hard, open: dialog(_mira)));
    shots.add(await shoot(t,
        size: const Size(960, 800), bg: _hard, open: dialog(_mira)));
    _wide = true;
    shots.add(await shoot(t,
        size: const Size(960, 800), bg: _calm, light: true, open: dialog(_mira)));
    await sheet(t, '7_wide_editor_stacked', wrap: 2, labels: [
      'Wide artwork on top',
      'Wide artwork below',
      'Showcase editor',
      'Showcase editor, light',
      'Editor in a narrow window',
      'Dialog in a narrow window',
      'Dialog, one board column',
      'One board column, wide artwork',
    ], [
      shots,
    ]);
  }, variant: _desktop);

  testWidgets('8 avatar shapes and large text', (t) async {
    final shots = <ui.Image>[
      for (final shape in AvatarShape.values)
        for (final peer in [_mira, _bare])
          await shoot(t,
              size: const Size(364, 560), bg: _hard, shape: shape, open: popup(peer)),
      await shoot(t,
          size: const Size(364, 900), bg: _hard, textScale: 1.5, open: popup(_mira)),
      await shoot(t,
          size: const Size(364, 900), bg: _hard, textScale: 2, open: popup(_mira)),
    ];
    await sheet(t, '8_shapes_and_text', wrap: 4, labels: [
      for (final shape in AvatarShape.values)
        for (final what in ['banner', 'no banner']) '${shape.name}, $what',
      'Text 1.5',
      'Text 2.0',
    ], [
      shots,
    ]);
  }, variant: _desktop);

  testWidgets('9 while the picture is on its way', (t) async {
    for (final light in [false, true]) {
      await sheet(t, '9_waiting_${light ? 'light' : 'dark'}',
          labels: ['Banner', 'No banner'], [
        for (final open in [popup, dialog])
          [
            for (final peer in [_mira, _bare])
              await shoot(t,
                  size: open == popup
                      ? const Size(364, 560)
                      : const Size(1240, 680),
                  bg: _waiting,
                  light: light,
                  open: open(peer)),
          ],
      ]);
    }
  }, variant: _desktop);

  testWidgets('9 while the phone picture is on its way', (t) async {
    await sheet(t, '9_waiting_phone', labels: ['Banner', 'No banner'], [
      for (final light in [false, true])
        [
          for (final peer in [_mira, _bare])
            await shoot(t,
                size: const Size(390, 844),
                bg: _waiting,
                light: light,
                open: phoneSheet(peer)),
        ],
    ]);
  }, variant: _phone);

  testWidgets('0 before and after', (t) async {
    await sheet(t, '0_before_after', labels: const ['Before', 'After'], [
      [
        for (final bg in ['', _calm])
          await shoot(t, size: const Size(1240, 680), bg: bg, open: dialog(_mira)),
      ],
      [
        for (final bg in ['', _calm])
          await shoot(t, size: const Size(364, 560), bg: bg, open: popup(_mira)),
      ],
    ]);
  }, variant: _desktop);
  // bg }
}

bool _meBare = false;

const _labels = [
  crdt_api.LabelFfi(labelId: 'a', name: 'Book club', color: '#8B5CF6', access: true),
  crdt_api.LabelFfi(labelId: 'b', name: 'Night shift', color: '#22C55E', access: false),
];

String _h(String c) => List.filled(64, c).join();

String get _board => jsonEncode({
      'v': 1,
      if (_wide != null) ...{
        'wide': {
          't': 'artwork',
          'd': {'image': _h('a'), 'caption': 'The whole wall, one evening'},
        },
        if (_wide == false) 'wideTop': false,
      },
      'left': [
        {
          't': 'now_playing',
          'd': {'name': 'Lanterns of Vell', 'year': 2025, 'cover': _h('2')},
        },
        {
          't': 'text',
          'd': {
            'title': 'Currently',
            'body': 'Painting avatar frames for the **Shop**. Ask me about '
                '*pixel art* or `lossless WebP`.',
          },
        },
        {
          't': 'artwork',
          'd': {'image': _h('a'), 'caption': 'Frame sketch, night shift'},
        },
      ],
      'right': [
        {
          't': 'favorite_game',
          'd': {
            'name': 'The Long Orbit',
            'year': 2019,
            'cover': _h('3'),
            'blurb': 'Twenty-two minutes I will never forget.',
          },
        },
        {
          't': 'game_shelf',
          'd': {
            'label': 'Backlog',
            'games': [
              {'name': 'Tidewalker', 'cover': _h('4')},
              {'name': 'Cinder Hill', 'cover': _h('5')},
              {'name': 'Moth & Moon', 'cover': _h('6')},
              {'name': 'Paper Harbour', 'cover': _h('7')},
            ],
          },
        },
      ],
    });

storage_api.UserProfile _profile(String peer, String name) =>
    storage_api.UserProfile(
      peerId: peer,
      displayName: name,
      status: 'Painting frames tonight, back after the third pot of tea',
      aboutMe: 'I draw avatar frames and banners for the Shop. Mostly night '
          'shifts, lots of tea. Ask me about pixel art, lossless WebP or why '
          'every banner is 2.5 to 1.',
      updatedAt: 0,
      twitchUsername: '',
      showcaseBoard: _board,
      avatarFrame: 'b:168',
      avatarAnim: '',
      bannerAnim: '',
      supportCreds: '',
      nameColor: '1:e0708a',
      background: _bg, // bg
    );

List<Override> _overrides() => [
      identityProvider.overrideWith(_Identity.new),
      profileProvider.overrideWith(_Profiles.new),
      avatarProvider.overrideWith(_Avatars.new),
      friendsProvider.overrideWith(_Friends.new),
      onlineIdentitiesProvider.overrideWith(_Online.new),
      shopAvailableProvider.overrideWithValue(false),
      for (final p in [_mira, _bare])
        twitchLoginProvider(p).overrideWithValue('marcelinepaints'),
    ];

class _Identity extends IdentityNotifier {
  @override
  IdentityState build() => const IdentityState(peerId: _me, isLoaded: true);
}

class _Profiles extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() => {
        for (final p in [_me, _mira, _bare])
          p: _profile(p, 'Marceline Oakhurst-Vandermeer of Harbour Street'),
      };
}

class _Avatars extends AvatarNotifier {
  @override
  Map<String, Uint8List> build() =>
      {for (final p in [_me, _mira, _bare]) p: _Art.avatar};

  @override
  Future<void> loadAvatar(String peerId) async {}
}

class _Friends extends FriendsNotifier {
  @override
  Map<String, FriendInfo> build() => {
        for (final p in [_mira, _bare])
          p: FriendInfo(
              peerId: p,
              status: 'accepted',
              direction: '',
              requestedAt: 0,
              updatedAt: 0),
      };
}

class _Online extends OnlineIdentitiesNotifier {
  @override
  Set<String> build() => {_mira, _bare};
}

class _Api implements RustLibApi {
  List<showcase_api.ShowcaseAsset> assets = const [];

  @override
  Future<Uint8List?> crateApiStorageGetBanner({required String peerId}) async =>
      peerId == _bare || (peerId == _me && _meBare) ? null : _Art.banner;

  // bg {
  @override
  Future<BackgroundArt?> crateApiNetworkGetProfileBackground(
          {required String value}) async =>
      value == _waiting
          ? null
          : BackgroundArt(still: value == _calm ? _Art.calm : _Art.hard);
  // bg }

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      null;

  @override
  Future<Uint8List?> crateApiStorageGetAvatar({required String peerId}) async =>
      _Art.avatar;

  @override
  Future<List<showcase_api.ShowcaseAsset>> crateApiShowcaseGetShowcaseAssets(
          {required String peerId}) async =>
      assets;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

/// Abstract test art, all drawn here.
class _Art {
  static late Uint8List calm, hard, banner, avatar;
  static final assets = <String, Uint8List>{};

  static Color hsl(double h, double s, double l) =>
      HSLColor.fromAHSL(1, h % 360, s, l).toColor();

  static void _sky(Canvas c, Size s, List<Color> colors) {
    c.drawRect(
        Offset.zero & s,
        Paint()
          ..shader = ui.Gradient.linear(Offset.zero, Offset(0, s.height), colors,
              [for (var i = 0; i < colors.length; i++) i / (colors.length - 1)]));
  }

  static void _hills(Canvas c, Size s, List<Color> colors, double from) {
    for (var i = 0; i < colors.length; i++) {
      final base = s.height * (from + (1 - from) * i / colors.length);
      final amp = s.height * 0.07;
      final p = Path()..moveTo(0, base);
      for (var x = 0.0; x <= s.width; x += 8) {
        final u = x / s.width * math.pi * 2;
        p.lineTo(
            x,
            base +
                amp * math.sin(u * (0.8 + i * 0.35) + i * 1.7) +
                amp * 0.4 * math.sin(u * (2.1 + i * 0.5) + i));
      }
      p
        ..lineTo(s.width, s.height)
        ..lineTo(0, s.height)
        ..close();
      c.drawPath(p, Paint()..color = colors[i]);
    }
  }

  static Future<void> build() async {
    calm = await _png(1600, 1000, (c, s) {
      _sky(c, s, [hsl(222, .45, .22), hsl(258, .34, .40), hsl(18, .55, .66)]);
      c.drawCircle(Offset(s.width * .5, s.height * .42), 120,
          Paint()..color = hsl(32, .8, .80));
      _hills(c, s, [
        hsl(268, .28, .38),
        hsl(252, .32, .29),
        hsl(236, .38, .21),
        hsl(226, .42, .14),
      ], .52);
    });
    hard = await _png(1600, 1000, (c, s) {
      final r = math.Random(7);
      c.drawRect(Offset.zero & s, Paint()..color = const Color(0xFFFFFFFF));
      const n = 50.0;
      for (var y = 0.0; y < s.height; y += n) {
        for (var x = 0.0; x < s.width; x += n) {
          final k = r.nextInt(6);
          final rect = Rect.fromLTWH(x, y, n, n);
          final color = switch (k) {
            0 || 1 => const Color(0xFF000000),
            2 || 3 => const Color(0xFFFFFFFF),
            4 => hsl(r.nextDouble() * 360, .95, .55),
            _ => const Color(0xFFFFE800),
          };
          c.drawRect(rect, Paint()..color = color);
          final ink = color.computeLuminance() > .4
              ? const Color(0xFF000000)
              : const Color(0xFFFFFFFF);
          final p = Paint()
            ..color = ink
            ..style = PaintingStyle.stroke
            ..strokeWidth = 5;
          switch (r.nextInt(4)) {
            case 0:
              for (var d = 6.0; d < n; d += 12) {
                c.drawLine(Offset(x + d, y), Offset(x + d, y + n), p);
              }
            case 1:
              c.drawCircle(rect.center, 15, p);
            case 2:
              c.drawLine(rect.topLeft, rect.bottomRight, p);
              c.drawLine(rect.topRight, rect.bottomLeft, p);
            default:
          }
        }
      }
    });
    banner = await _png(1200, 480, (c, s) {
      _sky(c, s, [hsl(196, .55, .26), hsl(174, .42, .50), hsl(46, .7, .74)]);
      c.drawCircle(Offset(s.width * .74, s.height * .40), 64,
          Paint()..color = hsl(46, .95, .86));
      _hills(c, s, [hsl(178, .40, .32), hsl(188, .48, .22), hsl(198, .5, .13)],
          .58);
    });
    avatar = await _png(256, 256, (c, s) {
      _sky(c, s, [hsl(28, .75, .66), hsl(346, .55, .50)]);
      for (var i = 0; i < 5; i++) {
        c.drawCircle(
            const Offset(128, 150),
            110.0 - i * 22,
            Paint()
              ..color = i.isEven ? hsl(230, .45, .22) : hsl(40, .85, .78));
      }
    });
    Future<Uint8List> cover(double h) => _png(264, 352, (c, s) {
          _sky(c, s, [hsl(h, .5, .30), hsl(h + 40, .55, .52)]);
          c.drawCircle(Offset(s.width * .5, s.height * .42), 66,
              Paint()..color = hsl(h + 170, .6, .72));
          _hills(c, s, [hsl(h + 10, .45, .26), hsl(h, .5, .15)], .62);
        });
    assets[_h('2')] = await cover(12);
    assets[_h('3')] = await cover(210);
    assets[_h('4')] = await cover(160);
    assets[_h('5')] = await cover(340);
    assets[_h('6')] = await cover(262);
    assets[_h('7')] = await cover(90);
    assets[_h('a')] = await _png(800, 420, (c, s) {
      _sky(c, s, [hsl(280, .35, .18), hsl(330, .4, .36)]);
      for (var i = 0; i < 9; i++) {
        c.drawCircle(
            Offset(60.0 + i * 86, 210 + 80 * math.sin(i * 1.1)),
            26.0 + i * 5,
            Paint()..color = hsl(300 + i * 14, .55, .62));
      }
    });
  }

  static Future<Uint8List> _png(
      int w, int h, void Function(Canvas, Size) paint) async {
    final rec = ui.PictureRecorder();
    paint(Canvas(rec), Size(w.toDouble(), h.toDouble()));
    final img = await rec.endRecording().toImage(w, h);
    final d = await img.toByteData(format: ui.ImageByteFormat.png);
    return d!.buffer.asUint8List();
  }
}
