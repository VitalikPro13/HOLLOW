import 'dart:typed_data';

import 'package:flutter/gestures.dart' show PointerDeviceKind, kSecondaryMouseButton;
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/core/providers/gif_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
import 'package:hollow/src/rust/api/gifs.dart' as gifs_api;
import 'package:hollow/src/rust/api/stickers.dart' as stickers_api;
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/emote_image.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/ui/chat/expression_manage.dart';
import 'package:hollow/src/ui/chat/gif_picker.dart' show PickerListDropdown;
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/chat/sticker_picker.dart';

String _h(int i) => i.toRadixString(16) * 64;

stickers_api.PersonalSticker _mine(int i, {String pack = ''}) =>
    stickers_api.PersonalSticker(
      pack: pack,
      hash: _h(i),
      name: 'mine$i',
      animated: false,
      w: 200,
      h: 200,
      source: 'upload',
    );

stickers_api.ServerSticker _server(int i) => stickers_api.ServerSticker(
      hash: _h(i),
      name: 'srv$i',
      pack: '',
      animated: false,
      w: 200,
      h: 200,
    );

/// A catalog whose network layer is faked at the RAW-FFI seam, so the real
/// cache / in-flight / timeout wrapper above it still runs (faking `page()`
/// wholesale is what hid the GIF picker's self-waiting `whenComplete`).
class _FakeCatalog extends StickerCatalog {
  final List<gifs_api.GifItem> items;
  int calls = 0;

  _FakeCatalog(this.items);

  @override
  Future<gifs_api.GifPage> fetchPage(String query, int page, String rating) async {
    calls++;
    return gifs_api.GifPage(
        items: items, page: page, hasNext: false, backoffUntil: 0);
  }

  @override
  Future<List<String>> fetchCategories() async => const [];
}

gifs_api.GifItem _remote(String id) => gifs_api.GifItem(
      id: '~$id',
      w: 200,
      h: 200,
      title: id,
      stillUrl: 'https://example.test/m/~$id.still.webp',
      smUrl: 'https://example.test/m/~$id.sm.webp',
      fullUrl: 'https://example.test/f/~$id',
    );

Future<ProviderContainer> _pump(
  WidgetTester tester, {
  List<stickers_api.PersonalSticker> mine = const [],
  List<stickers_api.ServerSticker> server = const [],
  List<RecentSticker> recents = const [],
  StickerCatalog? catalog,
  String? serverId,
  void Function(String token)? onSelect,
  Future<void> Function(String path, String fileName)? onSharePack,
  ExpressionManage? onManage,
  int permissions = 0,
}) async {
  final container = ProviderContainer(overrides: [
    myPermissionsProvider.overrideWith((ref, id) async => permissions),
    // Bytes: every hash resolves, so cells render an Image rather than the
    // pull placeholder.
    emoteBytesProvider.overrideWith((ref, hash) async => Uint8List(0)),
    personalStickersProvider.overrideWith((ref) async => mine),
    serverStickersProvider.overrideWith((ref, id) async => server),
    if (catalog != null) stickerCatalogProvider.overrideWithValue(catalog),
    gifAutoplayProvider.overrideWith(() => _FixedBool(false)),
  ]);
  addTearDown(container.dispose);
  if (recents.isNotEmpty) {
    // The notifier is local-only state; seeding it directly is the same
    // thing loadCached() would do.
    for (final r in recents.reversed) {
      container.read(stickerRecentsProvider.notifier).noteUsed(r);
    }
  }
  await tester.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: SizedBox(
            width: 360,
            height: 440,
            child: StickerPickerBody(
              // Fresh mount per call: Flutter reuses an element of the same
              // type in the same slot, which would carry the previous
              // test's selected tab across a re-pump.
              key: UniqueKey(),
              serverId: serverId,
              onSelect: onSelect ?? (_) {},
              onSharePack: onSharePack,
              onManage: onManage,
            ),
          ),
        ),
      ),
    ),
  );
  // The provider overrides are async — settle so the first frame is the
  // loaded one rather than the empty placeholder.
  await tester.pumpAndSettle();
  return container;
}

/// The sticker cells of the grid (the pack strip draws covers too).
Finder _cells() => find.descendant(
    of: find.byType(GridView), matching: find.byType(ChatAssetImage));

Finder _packTile(String label) =>
    find.bySemanticsLabel(label == 'All packs' ? label : 'Sticker pack $label');

Future<void> _choosePack(WidgetTester tester, String label) async {
  await tester.ensureVisible(_packTile(label));
  await tester.tap(_packTile(label));
  await tester.pump();
}

class _FixedBool extends GifAutoplayNotifier {
  final bool value;
  _FixedBool(this.value);
  @override
  bool build() => value;
}

void main() {
  testWidgets('opens on Mine in a DM, on Server inside a server',
      (tester) async {
    await _pump(tester, mine: [_mine(1)]);
    expect(find.text('Server'), findsNothing,
        reason: 'no Server tab without a server');

    await _pump(tester, server: [_server(1)], serverId: 's1');
    expect(find.text('Server'), findsOneWidget);
    // The server's sticker is what shows first.
    expect(find.byType(ChatAssetImage), findsOneWidget);
  });

  testWidgets('tabs switch between the local sources', (tester) async {
    await _pump(
      tester,
      mine: [_mine(1), _mine(2)],
      server: [_server(3)],
      serverId: 's1',
    );
    expect(find.byType(ChatAssetImage), findsOneWidget); // Server

    // pumpAndSettle, not pump: personalStickersProvider is only STARTED when
    // the Mine tab first watches it, so its future resolves after this frame.
    await tester.tap(find.text('Mine'));
    await tester.pumpAndSettle();
    expect(find.byType(ChatAssetImage), findsNWidgets(2));

    // The tab row scrolls, and the test font is wider than any real one.
    await tester.ensureVisible(find.text('Recent'));
    await tester.tap(find.text('Recent'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Stickers you send'), findsOneWidget);
  });

  testWidgets('picking emits a wire token and records a recent',
      (tester) async {
    String? token;
    final container = await _pump(
      tester,
      mine: [_mine(7)],
      onSelect: (t) => token = t,
    );
    await tester.tap(find.text('Mine'));
    await tester.pump();
    await tester.tap(find.byType(ChatAssetImage).first);
    await tester.pump();

    expect(token, '[a:s:${_h(7)}:200:200]');
    expect(container.read(stickerRecentsProvider).single.hash, _h(7));

    // The panel stays open — a mosaic is several stickers in one message.
    expect(find.byType(StickerPickerBody), findsOneWidget);
  });

  testWidgets('recents show newest first', (tester) async {
    final container = await _pump(tester, mine: [_mine(1), _mine(2)]);
    final notifier = container.read(stickerRecentsProvider.notifier);
    notifier.noteUsed(RecentSticker(hash: _h(1), w: 200, h: 200));
    notifier.noteUsed(RecentSticker(hash: _h(2), w: 200, h: 200));
    // Re-sending an older one moves it back to the front, not a duplicate.
    notifier.noteUsed(RecentSticker(hash: _h(1), w: 200, h: 200));
    final recents = container.read(stickerRecentsProvider);
    expect(recents.map((r) => r.hash).toList(), [_h(1), _h(2)]);
  });

  testWidgets('the KLIPY tab runs through the REAL catalog chain',
      (tester) async {
    final catalog = _FakeCatalog([_remote('a'), _remote('b')]);
    await _pump(tester, catalog: catalog);
    await tester.tap(find.text('KLIPY'));
    await tester.pumpAndSettle();

    expect(catalog.calls, 1);
    // Remote rows are network thumbnails, not asset-rail blobs.
    expect(find.byType(ChatAssetImage), findsNothing);
    expect(find.text('Powered by KLIPY'), findsOneWidget);
  });

  testWidgets('a KLIPY reply in flight can never land on a local tab',
      (tester) async {
    final catalog = _FakeCatalog([_remote('a')]);
    await _pump(tester, mine: [_mine(1)], catalog: catalog);
    await tester.tap(find.text('KLIPY'));
    await tester.pump(); // request issued, not yet settled
    await tester.tap(find.text('Mine'));
    await tester.pumpAndSettle();

    // Back on a local tab, showing the local sticker — not KLIPY results.
    expect(find.byType(ChatAssetImage), findsOneWidget);
  });

  testWidgets('the pack strip filters the vault and survives an empty pack',
      (tester) async {
    await _pump(tester, mine: [
      _mine(1, pack: 'autumn'),
      _mine(2, pack: 'autumn'),
      _mine(3),
    ]);
    await tester.tap(find.text('Mine'));
    await tester.pump();
    expect(_cells(), findsNWidgets(3));

    await _choosePack(tester, 'autumn');
    expect(_cells(), findsNWidgets(2));
    // The upload button names where the upload lands.
    expect(find.text('Upload to “autumn”'), findsOneWidget);

    await _choosePack(tester, 'All packs');
    expect(_cells(), findsNWidgets(3));
    expect(find.text('Upload a sticker'), findsOneWidget);
  });

  testWidgets('search filters the local vault without touching the network',
      (tester) async {
    final catalog = _FakeCatalog([_remote('a')]);
    await _pump(tester,
        mine: [_mine(1), _mine(2)], catalog: catalog);
    await tester.tap(find.text('Mine'));
    await tester.pump();
    await tester.enterText(find.byType(TextField), 'mine1');
    await tester.pump();

    expect(find.byType(ChatAssetImage), findsOneWidget);
    expect(catalog.calls, 0, reason: 'a local filter must not hit the proxy');
  });

  // ── Pack creation and management (issue #36) ────────────────────────

  testWidgets('a created pack is offered before it holds anything',
      (tester) async {
    // The whole point of declared packs: a pack is a COLUMN on the rows, so
    // an empty one has nowhere to live in the database and would vanish the
    // instant it was made.
    final container = await _pump(tester, mine: [_mine(1)]);
    await tester.tap(find.text('Mine'));
    await tester.pump();
    expect(_packTile('winter'), findsNothing);

    container.read(stickerPacksProvider.notifier).declare('winter');
    await tester.pump();

    // Selecting it shows the empty-pack hint, not "no matches".
    await _choosePack(tester, 'winter');
    expect(_cells(), findsNothing);
    expect(find.textContaining('This pack is empty'), findsOneWidget);
  });

  testWidgets('the All view shows a multi-pack sticker exactly once',
      (tester) async {
    // personal_stickers is keyed on (pack, hash), so one sticker in two packs
    // is two ROWS — rendering both reads as a duplicate rather than as
    // membership.
    await _pump(tester, mine: [
      _mine(1, pack: 'autumn'),
      _mine(1, pack: 'winter'),
      _mine(2),
    ]);
    await tester.tap(find.text('Mine'));
    await tester.pump();
    expect(_cells(), findsNWidgets(2));

    // …and still appears under each pack it belongs to.
    await _choosePack(tester, 'autumn');
    expect(_cells(), findsOneWidget);
    await _choosePack(tester, 'winter');
    expect(_cells(), findsOneWidget);
  });

  testWidgets('the strip follows the order set in Manage, Ungrouped first',
      (tester) async {
    final container = await _pump(tester, mine: [
      _mine(1, pack: 'autumn'),
      _mine(2, pack: 'winter'),
      _mine(3, pack: 'spring'),
      _mine(4),
    ]);
    await tester.tap(find.text('Mine'));
    await tester.pump();
    double x(String pack) => tester.getCenter(_packTile(pack)).dx;
    // No order set yet: packs by name.
    expect(x('autumn'), lessThan(x('spring')));
    expect(x('spring'), lessThan(x('winter')));

    container
        .read(stickerPackOrderProvider.notifier)
        .setOrder(['winter', 'autumn']);
    await tester.pump();
    expect(x('All packs'), lessThan(x('Ungrouped')));
    expect(x('Ungrouped'), lessThan(x('winter')));
    expect(x('winter'), lessThan(x('autumn')));
    // A pack the order does not name yet follows it.
    expect(x('autumn'), lessThan(x('spring')));
  });

  testWidgets('Ungrouped shows in the strip only while it holds stickers',
      (tester) async {
    await _pump(tester, mine: [_mine(1, pack: 'autumn')]);
    await tester.tap(find.text('Mine'));
    await tester.pump();
    expect(_packTile('Ungrouped'), findsNothing);
    expect(_packTile('autumn'), findsOneWidget);
  });

  Finder footerButton(String label) => find.byWidgetPredicate(
      (w) => w is HollowIconButton && w.label == label);

  testWidgets('Share to this chat only appears when there is a chat to share to',
      (tester) async {
    await _pump(tester, mine: [_mine(1, pack: 'autumn')]);
    await tester.tap(find.text('Mine'));
    await tester.pump();
    await _choosePack(tester, 'autumn');
    expect(footerButton('Share “autumn” to this chat'), findsNothing,
        reason: 'no onSharePack host means nowhere to send it');
  });

  testWidgets('a pack is shared from a button you can see (#192)',
      (tester) async {
    String? shared;
    await _pump(tester,
        mine: [_mine(1, pack: 'autumn'), _mine(2)],
        onSharePack: (_, name) async => shared = name);
    await tester.tap(find.text('Mine'));
    await tester.pump();
    expect(find.byWidgetPredicate(
            (w) => w is HollowIconButton && w.label.startsWith('Share')),
        findsNothing,
        reason: 'All packs is a view, not a pack to share');

    await _choosePack(tester, 'autumn');
    expect(footerButton('Share “autumn” to this chat'), findsOneWidget);

    // Ungrouped is not a pack with a name, so it has no share either.
    await _choosePack(tester, 'Ungrouped');
    expect(find.byWidgetPredicate(
            (w) => w is HollowIconButton && w.label.startsWith('Share')),
        findsNothing);
    expect(shared, isNull);
  });

  testWidgets('Manage opens the stickers page, and only from a host that can',
      (tester) async {
    await _pump(tester, mine: [_mine(1, pack: 'autumn')]);
    await tester.tap(find.text('Mine'));
    await tester.pump();
    expect(footerButton('Manage stickers'), findsNothing,
        reason: 'no host to open Settings from');

    ExpressionManageTarget? opened;
    await _pump(tester,
        mine: [_mine(1, pack: 'autumn')], onManage: (t) => opened = t);
    await tester.tap(find.text('Mine'));
    await tester.pump();
    await tester.tap(footerButton('Manage stickers'));
    expect(opened, ExpressionManageTarget.stickers);
    // Rename, save and delete moved out of the picker.
    expect(find.text('Rename pack'), findsNothing);
    expect(find.text('Add pack'), findsNothing);
  });

  testWidgets('the Server tab links to its page only for a sticker manager',
      (tester) async {
    ExpressionManageTarget? opened;
    await _pump(tester,
        server: [_server(1)],
        serverId: 's1',
        permissions: Permission.manageEmotes,
        onManage: (t) => opened = t);
    await tester.tap(footerButton('Manage server stickers'));
    expect(opened, ExpressionManageTarget.serverStickers);

    await _pump(tester,
        server: [_server(1)], serverId: 's1', permissions: 0, onManage: (_) {});
    expect(footerButton('Manage server stickers'), findsNothing);
  });

  testWidgets('the list dropdown shows its options button only with options',
      (tester) async {
    Offset? openedAt;
    Future<void> pumpDropdown(ValueChanged<Offset>? onOptions) =>
        tester.pumpWidget(MaterialApp(
          theme: HollowThemeData.dark(),
          home: Scaffold(
            body: Center(
              child: PickerListDropdown(
                label: 'cats',
                semanticLabel: 'Favourites list: cats',
                optionsLabel: 'List options',
                onOpen: (_) {},
                onOptions: onOptions,
              ),
            ),
          ),
        ));

    await pumpDropdown(null);
    expect(footerButton('List options'), findsNothing);

    await pumpDropdown((at) => openedAt = at);
    await tester.tap(footerButton('List options'));
    expect(openedAt, isNotNull);
  });

  testWidgets('the list chip keeps one size with or without options',
      (tester) async {
    Future<(Size, Size)> sizes(ValueChanged<Offset>? onOptions) async {
      await tester.pumpWidget(MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Align(
            alignment: Alignment.topLeft,
            child: PickerListDropdown(
              label: 'autumn',
              semanticLabel: 'Sticker pack: autumn',
              onOpen: (_) {},
              onOptions: onOptions,
            ),
          ),
        ),
      ));
      final chip = find.byType(HollowChip);
      final painted = find
          .descendant(of: chip, matching: find.byType(HollowPressable))
          .first;
      return (tester.getSize(painted), tester.getSize(chip));
    }

    final (paintedWithout, boxWithout) = await sizes(null);
    final (paintedWith, boxWith) = await sizes((_) {});
    // One chip size: the row's height is never the chip's.
    expect(paintedWithout.height, paintedWith.height);
    expect(paintedWithout.height, lessThan(32));
    expect(boxWithout.height, boxWith.height);
    if (HollowChip.onTouchPlatform) {
      expect(boxWith.height, greaterThanOrEqualTo(HollowChip.touchSize),
          reason: 'a finger gets a full target around the painted chip');
    }
  },
      variant: const TargetPlatformVariant(
          {TargetPlatform.windows, TargetPlatform.android}));

  testWidgets('Add to pack opens a second menu listing the packs it is not in',
      (tester) async {
    // Two-level menus only work because showGifMenu dismisses the first menu
    // BEFORE running the item's onTap — otherwise the second would open
    // behind a full-screen barrier that eats the next tap.
    final container = await _pump(tester, mine: [
      _mine(1, pack: 'autumn'),
      _mine(2, pack: 'winter'),
    ]);
    container.read(stickerPacksProvider.notifier).declare('spring');
    await tester.tap(find.text('Mine'));
    await tester.pump();

    // Right-click on desktop; a hold there is the preview (#159).
    await tester.tap(_cells().first,
        buttons: kSecondaryMouseButton, kind: PointerDeviceKind.mouse);
    await tester.pumpAndSettle();
    expect(find.text('Add to pack…'), findsOneWidget);

    await tester.tap(find.text('Add to pack…'));
    await tester.pumpAndSettle();

    // These exist ONLY in the menu.
    expect(find.text('Add to pack'), findsOneWidget, reason: 'menu header');
    expect(find.text('New pack…'), findsOneWidget);

    // 'autumn' is where this sticker already lives, so it must not be offered.
    expect(find.text('winter'), findsOneWidget);
    expect(find.text('spring'), findsOneWidget);
    expect(find.text('autumn'), findsNothing,
        reason: 'the pack it is already in is not offered again');
  });

  group('declared packs', () {
    test('reject a duplicate name rather than silently merging', () {
      final container = ProviderContainer();
      addTearDown(container.dispose);
      final packs = container.read(stickerPacksProvider.notifier);

      expect(packs.declare('autumn'), isTrue);
      expect(packs.declare('autumn'), isFalse);
      // Case-insensitive: two packs differing only in case are the same pack
      // to a human, and merging one into the other would lose the split they
      // were drawing.
      expect(packs.declare('AUTUMN'), isFalse);
      expect(packs.declare(' autumn '), isFalse);
      expect(container.read(stickerPacksProvider), ['autumn']);
    });

    test('ignore an empty name', () {
      final container = ProviderContainer();
      addTearDown(container.dispose);
      final packs = container.read(stickerPacksProvider.notifier);
      expect(packs.declare(''), isFalse);
      expect(packs.declare('   '), isFalse);
      expect(container.read(stickerPacksProvider), isEmpty);
    });

    test('rename and forget keep the list in step', () {
      final container = ProviderContainer();
      addTearDown(container.dispose);
      final packs = container.read(stickerPacksProvider.notifier);

      packs.declare('autumn');
      packs.declare('winter');
      packs.rename('autumn', 'fall');
      expect(container.read(stickerPacksProvider), ['fall', 'winter']);

      packs.forget('fall');
      expect(container.read(stickerPacksProvider), ['winter']);
    });
  });

  group('pack order', () {
    stickers_api.PersonalSticker row(String pack) => _mine(1, pack: pack);

    test('Ungrouped first, then the order, then the rest by name', () {
      final packs = orderedStickerPacks(
        rows: [row('b'), row(''), row('a'), row('c')],
        declared: const ['d'],
        order: const ['c', 'gone', 'a'],
      );
      expect(packs, ['', 'c', 'a', 'b', 'd']);
    });

    test('an empty Ungrouped is left out', () {
      expect(
          orderedStickerPacks(
              rows: [row('a')], declared: const [], order: const []),
          ['a']);
    });

    test('a rename keeps the place and a merge keeps one entry', () {
      final container = ProviderContainer();
      addTearDown(container.dispose);
      final order = container.read(stickerPackOrderProvider.notifier);
      order.setOrder(['a', 'b', 'c']);
      order.rename('b', 'x');
      expect(container.read(stickerPackOrderProvider), ['a', 'x', 'c']);
      order.rename('x', 'a');
      expect(container.read(stickerPackOrderProvider), ['a', 'c']);
      order.forget('c');
      expect(container.read(stickerPackOrderProvider), ['a']);
    });
  });
}
