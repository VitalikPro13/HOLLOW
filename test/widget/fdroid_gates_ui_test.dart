/// The F-Droid build's surfaces (issue #56), each beside the ordinary build's:
/// no search in KLIPY, FrankerFaceZ or IGDB, texts that stay true without it,
/// the question about news and outage notices, and the wake-up service step.
library;

import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/models/showcase_board.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/gif_library_provider.dart';
import 'package:hollow/src/core/providers/gif_provider.dart';
import 'package:hollow/src/core/providers/home_setup_provider.dart';
import 'package:hollow/src/core/providers/notices_choice_provider.dart';
import 'package:hollow/src/core/providers/own_gif_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
import 'package:hollow/src/core/services/gif_thumb_cache.dart';
import 'package:hollow/src/core/services/unified_push_service.dart';
import 'package:hollow/src/rust/api/gifs.dart' as gifs_api;
import 'package:hollow/src/rust/api/own_gifs.dart' as own_gifs_api;
import 'package:hollow/src/rust/api/showcase.dart' as showcase_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/emoji_picker.dart';
import 'package:hollow/src/ui/chat/gif_picker.dart';
import 'package:hollow/src/ui/chat/sticker_picker.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/dialogs/showcase_editor.dart';
import 'package:hollow/src/ui/dialogs/showcase_editor_phone.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';
import 'package:hollow/src/ui/settings/pages/expressions_page.dart';
import 'package:hollow/src/ui/settings/pages/network_page.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/shell/home_dashboard.dart' show homeShowsSetup;
import 'package:hollow/src/ui/shell/home_inbox.dart';
import 'package:hollow/src/ui/shell/system_status_banner.dart';
import 'package:unifiedpush/unifiedpush.dart' show PushEndpoint, PushMessage;

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

class _Api implements RustLibApi {
  final settings = <String, String>{};
  bool writable = true;
  final picks = <String>[];

  @override
  Future<List<bool>> crateApiGifsGifMediaUrlsPermitted(
          {required List<String> urls}) async =>
      [for (final _ in urls) true];

  @override
  Future<gifs_api.StoredGif> crateApiGifsGifFetchAndStore(
      {required String id, String? sourceUrl}) async {
    picks.add(id);
    throw StateError('offline');
  }

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      settings[key];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    if (!writable) throw StateError('store closed');
    settings[key] = value;
  }

  @override
  Future<List<String>> crateApiGifsGifRatings() async => const ['g', 'pg-13'];

  @override
  Future<List<showcase_api.ShowcaseAsset>> crateApiShowcaseGetShowcaseAssets(
          {required String peerId}) async =>
      const [];

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Setup extends HomeSetupNotifier {
  @override
  HomeSetupState build() => const HomeSetupState(loaded: true, phraseSaved: true);
}

/// Setup done but for what [hidden] says, or not read yet.
class _SetupAt extends HomeSetupNotifier {
  _SetupAt({this.loaded = true, this.hidden = false});
  final bool loaded;
  final bool hidden;
  @override
  HomeSetupState build() =>
      HomeSetupState(loaded: loaded, phraseSaved: true, hidden: hidden);
}

class _Servers extends ServerListNotifier {
  _Servers(this.some);
  final bool some;
  @override
  Map<String, ServerInfo> build() => some ? testServers : const {};
}

class _Choice extends NoticesChoiceNotifier {
  _Choice(this.seed);
  final NoticesChoice seed;
  @override
  NoticesChoice build() => seed;
}

/// A board with one block of each kind of game.
class _Profiles extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() => {
        kLocalPeerId: storage_api.UserProfile(
          peerId: kLocalPeerId,
          displayName: 'Mira',
          status: '',
          aboutMe: '',
          updatedAt: 0,
          twitchUsername: '',
          showcaseBoard: const ShowcaseBoard(left: [
            ShowcaseBlock(
                type: ShowcaseBlockType.nowPlaying, data: {'name': 'Tunic'}),
            ShowcaseBlock(
                type: ShowcaseBlockType.favoriteGame,
                data: {'name': 'Outer Wilds', 'blurb': 'Twenty-two minutes'}),
            ShowcaseBlock(type: ShowcaseBlockType.gameShelf, data: {
              'label': 'Backlog',
              'games': [
                {'name': 'Hades'},
              ],
            }),
          ]).encode(),
          avatarFrame: '',
          avatarAnim: '',
          bannerAnim: '',
          supportCreds: '',
          nameColor: '',
          background: '',
        ),
      };
}

const _saved = gifs_api.GifItem(
  id: 'fav',
  w: 200,
  h: 150,
  title: 'Dancing cat',
  stillUrl: '${kDefaultGifProxyUrl}m/fav.still.webp',
  smUrl: '${kDefaultGifProxyUrl}m/fav.sm.webp',
  fullUrl: '${kDefaultGifProxyUrl}f/fav',
);

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.settings.clear();
    api.picks.clear();
    api.writable = true;
    UnifiedPushController.supportedForTest = true;
    UnifiedPushController.instance.worked.value = false;
    UnifiedPushController.instance.offerPick.value = false;
    UnifiedPushController.instance.pickTurnedDown.value = false;
    UnifiedPushController.instance.status.value = UnifiedPushStatus.off;
  });
  tearDown(() {
    UnifiedPushController.supportedForTest = null;
    UnifiedPushController.googlePushForTest = null;
  });

  Future<ProviderContainer> pump(
    WidgetTester tester,
    Widget child, {
    required bool fdroid,
    List<Override> extra = const [],
    void Function(ProviderContainer)? seed,
    Size size = const Size(400, 2400),
  }) async {
    UnifiedPushController.googlePushForTest = !fdroid;
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final container = ProviderContainer(
      overrides: hollowTestOverrides(extra: [
        onlineCatalogsProvider.overrideWithValue(!fdroid),
        noticesAskFirstProvider.overrideWithValue(fdroid),
        homeSetupProvider.overrideWith(_Setup.new),
        personalGifsProvider.overrideWith((ref) async => const [
              own_gifs_api.PersonalGif(
                  hash: 'aa', name: 'Mine one', w: 4, h: 3, source: 'upload'),
            ]),
        personalEmotesProvider.overrideWith((ref) async => const []),
        personalStickersProvider.overrideWith((ref) async => const []),
        emoteBytesProvider.overrideWith((ref, hash) async => Uint8List(0)),
        ...extra,
      ]),
    );
    addTearDown(container.dispose);
    seed?.call(container);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(body: child),
      ),
    ));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
    return container;
  }

  Widget settings(Widget page) => SettingsDensity(
      touch: true, child: SingleChildScrollView(child: page));

  /// Runs [body] for the F-Droid build and for every other one.
  void both(String name, Future<void> Function(WidgetTester, bool fdroid) body) {
    for (final fdroid in [true, false]) {
      testWidgets('$name (${fdroid ? 'F-Droid' : 'ordinary'})', (tester) async {
        await body(tester, fdroid);
        // The pickers' still-running loads.
        await tester.pump(const Duration(seconds: 30));
      });
    }
  }

  group('the GIF picker', () {
    Widget picker() => GifPickerBody(onSelect: (_) {});

    both('offers Popular only with the catalogue', (tester, fdroid) async {
      await pump(tester, picker(), fdroid: fdroid);
      final other = fdroid ? findsNothing : findsOneWidget;
      expect(find.text('Popular'), other);
      expect(find.text('Search KLIPY'), other);
      expect(find.text('Powered by KLIPY'), other);
      expect(find.text('Favourites'), other, reason: 'nothing to star');
      expect(find.text('Mine'), findsOneWidget);
      expect(find.text('Recent'), findsOneWidget);
      expect(find.text('Upload a GIF'), fdroid ? findsOneWidget : findsNothing);
      expect(find.text('Search your GIFs'),
          fdroid ? findsOneWidget : findsNothing);
    });

    // What an ordinary build, a linked computer or a backup left: rows saved
    // over the proxy, and rows saved with a personal key.
    for (final (what, base) in [
      ('the proxy', 'm/cat.still.webp'),
      ('a personal key', 'https://static.klipy.com/still.webp'),
    ]) {
      final sm = base.replaceFirst('still', 'sm');
      final row = '{"id":"cat","w":10,"h":10,"t":"Dancing cat","p":"$base",'
          '"s":"$sm","f":"${base.startsWith('m/') ? 'f/cat' : base}"}';
      final own = 'ab' * 32;
      final library = '{"recents":[$row,{"id":"$own","w":4,"h":3,"t":"",'
          '"hash":"$own"}],"favorites":[$row],'
          '"collections":[{"id":"c","n":"Cats","g":["cat"]}]}';

      both('a saved KLIPY row asks nobody without the catalogue ($what)',
          (tester, fdroid) async {
        final asked = <String>[];
        GifThumbCache.debugFetch = (url) async {
          asked.add(url);
          throw StateError('offline');
        };
        // The widgets' gate alone: the cache's own is tested by itself.
        GifThumbCache.onlineForTest = true;
        addTearDown(() {
          GifThumbCache.debugFetch = null;
          GifThumbCache.onlineForTest = null;
        });
        api.settings['gif_library'] = library;
        final c = await pump(tester, picker(), fdroid: fdroid, extra: [
          gifCatalogProvider.overrideWithValue(GifCatalog(online: false)),
        ]);
        await c.read(gifLibraryProvider.notifier).loadCached();
        await tester.pump();
        expect(find.text('Favourites'), fdroid ? findsNothing : findsOneWidget);

        await tester.ensureVisible(find.text('Recent'));
        await tester.pump();
        await tester.tap(find.text('Recent'));
        await tester.pump();
        await tester.pump(const Duration(seconds: 1));
        final cat = find.bySemanticsLabel(RegExp('Dancing cat'));
        expect(cat, fdroid ? findsNothing : findsWidgets);
        if (!fdroid) await tester.tap(cat.first, warnIfMissed: false);
        await tester.pump(const Duration(seconds: 1));
        expect([...asked, ...api.picks], fdroid ? isEmpty : isNotEmpty);
        expect(find.text('No recent GIFs'), findsNothing,
            reason: 'your own is still there');
        expect(api.settings['gif_library'], library, reason: 'and the rows');
      });
    }

    testWidgets('with only KLIPY rows, Recent is empty', (tester) async {
      await pump(tester, picker(),
          fdroid: true,
          seed: (c) => c.read(gifLibraryProvider.notifier).noteUsed(_saved));
      await tester.tap(find.text('Recent'));
      await tester.pump();
      expect(find.text('No recent GIFs'), findsOneWidget);
      expect(find.text('Powered by KLIPY'), findsNothing);
    });

    testWidgets('a search on Recent goes by the names of your own GIFs',
        (tester) async {
      await pump(tester, picker(),
          fdroid: true,
          seed: (c) =>
              c.read(gifLibraryProvider.notifier).noteUsedOwn('aa', 4, 3));
      await tester.tap(find.text('Recent'));
      await tester.pump();
      await tester.enterText(find.byType(EditableText).first, 'dog');
      await tester.pump();
      expect(find.text('No matches'), findsOneWidget);
      await tester.enterText(find.byType(EditableText).first, 'MINE o');
      await tester.pump();
      expect(find.text('No matches'), findsNothing);
      expect(find.text('No recent GIFs'), findsNothing);
      await tester.pump(const Duration(seconds: 30));
    });
  });

  both('the emoji picker has an FFZ tab only with the catalogue',
      (tester, fdroid) async {
    await pump(
        tester, EmojiPickerBody(serverId: null, onSelect: (_) {}),
        fdroid: fdroid);
    expect(find.text('FFZ'), fdroid ? findsNothing : findsOneWidget);
    await tester.tap(find.text('Mine'));
    await tester.pump();
    await tester.pump();
    expect(find.textContaining('FFZ'), fdroid ? findsNothing : findsWidgets);
    expect(find.text('Upload one to start.'),
        fdroid ? findsOneWidget : findsNothing);
  });

  both('the sticker picker never reopens on a KLIPY tab that is gone',
      (tester, fdroid) async {
    await pump(tester, StickerPickerBody(onSelect: (_) {}),
        fdroid: fdroid,
        seed: (c) => c.read(stickerLastTabProvider.notifier).noteTab(
            fdroid ? StickerPickerTab.klipy.name : StickerPickerTab.mine.name));
    expect(find.text('KLIPY'), fdroid ? findsNothing : findsOneWidget);
    expect(find.text('Powered by KLIPY'), findsNothing);
    expect(find.text('Upload artwork to start.'),
        fdroid ? findsOneWidget : findsNothing);
  });

  both('Settings, Network names no GIF service without one',
      (tester, fdroid) async {
    await pump(tester, settings(const NetworkSettingsPage()),
        fdroid: fdroid,
        extra: [
          noticesChoiceProvider.overrideWith(() => _Choice(
              fdroid ? NoticesChoice.unanswered : NoticesChoice.on)),
        ]);
    await tester.tap(find.text('Advanced'));
    await tester.pumpAndSettle();
    final other = fdroid ? findsNothing : findsOneWidget;
    expect(find.text('GIFs and link previews'), other);
    expect(find.text('GIF rating'), other);
    expect(find.text('Play GIFs automatically'), other);
    expect(find.text('Your own KLIPY key'), other);
    expect(find.text('GIF proxy'), other);
    expect(find.textContaining('KLIPY'), fdroid ? findsNothing : findsWidgets);
    expect(find.textContaining('GIF'), fdroid ? findsNothing : findsWidgets);
    expect(find.text('Previews for links I send'), findsOneWidget);
    expect(find.text('Social preview proxy'), findsOneWidget);
    expect(find.text('News and outage notices'),
        fdroid ? findsOneWidget : findsNothing);
  });

  testWidgets('the notices switch starts off, saves, and says when it cannot',
      (tester) async {
    final c = await pump(tester, settings(const NetworkSettingsPage()),
        fdroid: true,
        extra: [
          noticesChoiceProvider
              .overrideWith(() => _Choice(NoticesChoice.unanswered)),
        ]);
    final toggle = find.byWidgetPredicate((w) =>
        w is HollowToggle && w.semanticLabel == 'News and outage notices');
    bool on() => tester.widget<HollowToggle>(toggle).value;
    expect(on(), isFalse);
    api.writable = false;
    await tester.tap(toggle);
    await tester.pump();
    await tester.pump();
    expect(on(), isFalse);
    expect(find.text('Could not save that setting'), findsOneWidget);
    api.writable = true;
    await tester.tap(toggle);
    await tester.pump();
    await tester.pump();
    expect(on(), isTrue);
    expect(api.settings[kNoticesChoiceKey], '1');
    await tester.tap(toggle);
    await tester.pump();
    expect(c.read(noticesChoiceProvider), NoticesChoice.off);
    await tester.pump(const Duration(seconds: 10));
  });

  group('Settings, Stickers GIFs and emotes', () {
    both('says nothing of a tab that is gone', (tester, fdroid) async {
      final c = await pump(
          tester, settings(const ExpressionsSettingsPage()),
          fdroid: fdroid);
      c.read(expressionsTabProvider.notifier).state = ExpressionsTab.emotes;
      await tester.pump();
      expect(find.textContaining('FFZ'), fdroid ? findsNothing : findsOneWidget);
      c.read(expressionsTabProvider.notifier).state = ExpressionsTab.gifs;
      await tester.pump();
      expect(find.text('Favourite lists'),
          fdroid ? findsNothing : findsOneWidget);
    });

    both('lists of KLIPY favourites show only with the catalogue',
        (tester, fdroid) async {
      await pump(tester, settings(const ExpressionsSettingsPage()),
          fdroid: fdroid, seed: (c) {
        c.read(expressionsTabProvider.notifier).state = ExpressionsTab.gifs;
        c.read(gifLibraryProvider.notifier).createCollection('Cats');
      });
      expect(find.text('Favourite lists'),
          fdroid ? findsNothing : findsOneWidget);
      expect(find.text('Cats'), fdroid ? findsNothing : findsOneWidget);
    });
  });

  group('the showcase editor', () {
    final profiles = profileProvider.overrideWith(_Profiles.new);
    const adds = ['Now playing', 'Favourite game', 'Game shelf'];

    Future<void> openBlock(WidgetTester tester, String label) async {
      await tester.tap(find.bySemanticsLabel('$label options'));
      await tester.pumpAndSettle();
    }

    both('on a phone adds a game only where one can be found',
        (tester, fdroid) async {
      await pump(tester, const ShowcaseEditorPhonePage(),
          fdroid: fdroid, extra: [profiles]);
      await tester.pumpAndSettle();
      for (final name in ['Tunic', 'Outer Wilds', 'Hades']) {
        expect(find.text(name), findsOneWidget, reason: 'still shown');
      }
      await tester.tap(find.text('Add block').first);
      await tester.pumpAndSettle();
      for (final hint in [
        'The game you are playing right now',
        'One game, and why it stays with you',
        'Up to 8 games, like a backlog',
      ]) {
        expect(find.text(hint), fdroid ? findsNothing : findsOneWidget);
      }
      expect(find.text('An image or GIF, with a caption'), findsOneWidget);
    });

    testWidgets('on a phone a game block keeps what needs no search',
        (tester) async {
      await pump(tester, const ShowcaseEditorPhonePage(),
          fdroid: true, extra: [profiles]);
      await tester.pumpAndSettle();

      await openBlock(tester, 'Now playing');
      expect(find.text('Change game'), findsNothing);
      expect(find.text('Move down'), findsOneWidget);
      await tester.tap(find.text('Remove'));
      await tester.pumpAndSettle();
      expect(find.text('Tunic'), findsNothing);

      await openBlock(tester, 'Favourite game');
      expect(find.text('Change game'), findsNothing);
      await tester.tap(find.text('Edit why this game'));
      await tester.pumpAndSettle();
      expect(find.text('Why this game?'), findsOneWidget);
      expect(find.text('Change game'), findsNothing);
      await tester.testTextInput.receiveAction(TextInputAction.done);
      await tester.pumpAndSettle();

      await openBlock(tester, 'Backlog');
      await tester.tap(find.text('Edit shelf'));
      await tester.pumpAndSettle();
      expect(find.text('Shelf name'), findsOneWidget);
      expect(find.text('Add a game'), findsNothing);
    });

    both('on a wide screen follows the same rule', (tester, fdroid) async {
      await pump(tester, const ShowcaseEditorDialog(),
          fdroid: fdroid, extra: [profiles], size: const Size(1440, 900));
      await tester.pumpAndSettle();
      expect(find.bySemanticsLabel('Change game'),
          fdroid ? findsNothing : findsOneWidget);
      await tester.tap(find.text('Add block').first);
      await tester.pumpAndSettle();
      expect(find.text('Artwork'), findsOneWidget);
      // The blocks on the board carry the same names as headers.
      for (final a in adds.take(2)) {
        expect(find.text(a), findsNWidgets(fdroid ? 1 : 2), reason: a);
      }
      expect(find.text(adds.last), fdroid ? findsNothing : findsOneWidget);
    });
  });

  group('Home', () {
    const question = 'Show news and outage notices?';

    Future<ProviderContainer> home(WidgetTester tester, NoticesChoice choice,
            {bool fdroid = true}) =>
        pump(tester, const HomeAttention(actions: DesktopHomeActions()),
            fdroid: fdroid,
            extra: [noticesChoiceProvider.overrideWith(() => _Choice(choice))]);

    testWidgets('asks about notices once', (tester) async {
      for (final answered in NoticesChoice.values) {
        await tester.pumpWidget(const SizedBox());
        await home(tester, answered);
        expect(find.text(question),
            answered == NoticesChoice.unanswered ? findsOneWidget : findsNothing,
            reason: '$answered');
      }
    });

    for (final (button, saved, choice) in [
      ('No thanks', '0', NoticesChoice.off),
      ('Show them', '1', NoticesChoice.on),
    ]) {
      testWidgets('"$button" is the answer', (tester) async {
        final c = await home(tester, NoticesChoice.unanswered);
        await tester.tap(find.text(button));
        await tester.pump();
        await tester.pump();
        expect(c.read(noticesChoiceProvider), choice);
        expect(api.settings[kNoticesChoiceKey], saved);
        expect(find.text(question), findsNothing);
      });
    }

    testWidgets('a yes that cannot be saved says so and asks again',
        (tester) async {
      api.writable = false;
      await home(tester, NoticesChoice.unanswered);
      await tester.tap(find.text('Show them'));
      await tester.pump();
      await tester.pump();
      expect(find.text("Couldn't save your answer. Try again."), findsOneWidget);
      expect(find.text(question), findsOneWidget);
      await tester.pump(const Duration(seconds: 10));
    });

    Finder step() => find.text('Pick a wake-up service');

    both('has the wake-up step only without Google', (tester, fdroid) async {
      await pump(tester, const HomeSetupChecklist(), fdroid: fdroid);
      expect(step(), fdroid ? findsOneWidget : findsNothing);
      expect(find.textContaining(fdroid ? ' / 7' : ' / 6'), findsOneWidget);
    });

    testWidgets('the wake-up step is done once a service worked',
        (tester) async {
      await pump(tester, const HomeSetupChecklist(), fdroid: true);
      expect(find.text('Pick a service'), findsOneWidget);
      UnifiedPushController.instance.worked.value = true;
      await tester.pump();
      await tester.pump();
      expect(step(), findsOneWidget);
      expect(find.text('Pick a service'), findsNothing);
    });

    testWidgets('someone who said Off is not shown the step again',
        (tester) async {
      await pump(tester, const HomeSetupChecklist(), fdroid: true);
      expect(step(), findsOneWidget, reason: 'never answered');
      UnifiedPushController.instance.pickTurnedDown.value = true;
      await tester.pump();
      await tester.pump();
      expect(step(), findsNothing);
      expect(find.textContaining(' / 6'), findsOneWidget);
    });

    testWidgets('the wake-up step opens Settings, Notifications',
        (tester) async {
      final opened = <String>[];
      await pump(tester, HomeSetupChecklist(actions: _Actions(opened)),
          fdroid: true);
      await tester.tap(find.text('Pick a service'));
      expect(opened, ['notifications']);
    });
  });

  group('Home, with nothing to wake the phone', () {
    final push = UnifiedPushController.instance;
    Finder offer() => find.text('Pick a wake-up service');

    /// Home's two strips as a phone lays them out: a friend, and a server or none.
    Future<ProviderContainer> home(
      WidgetTester tester, {
      bool fdroid = true,
      bool server = true,
      bool loaded = true,
      bool hidden = false,
      bool conversations = false,
      NoticesChoice notices = NoticesChoice.off,
      List<String>? opened,
      List<Override> extra = const [],
    }) =>
        pump(
          tester,
          Consumer(
            builder: (context, ref, _) => Column(children: [
              HomeAttention(actions: _Actions(opened ?? [])),
              if (homeShowsSetup(ref))
                HomeSetupChecklist(
                    actions: _Actions(opened ?? []), compact: conversations),
            ]),
          ),
          fdroid: fdroid,
          extra: [
            homeSetupProvider
                .overrideWith(() => _SetupAt(loaded: loaded, hidden: hidden)),
            serverListProvider.overrideWith(() => _Servers(server)),
            noticesChoiceProvider.overrideWith(() => _Choice(notices)),
            ...extra,
          ],
        );

    testWidgets('offers a service once the setup list is gone', (tester) async {
      push.offerPick.value = true;
      final opened = <String>[];
      await home(tester, opened: opened);
      expect(find.text('Get Set Up'), findsNothing);
      expect(offer(), findsOneWidget);
      await tester.tap(find.text('Pick a service'));
      expect(opened, ['notifications']);

      push.offerPick.value = false;
      await tester.pump();
      await tester.pump();
      expect(offer(), findsNothing, reason: 'a service was picked');
    });

    testWidgets('leaves it to the setup list while that is there',
        (tester) async {
      push.offerPick.value = true;
      await home(tester, server: false);
      expect(find.text('Get Set Up'), findsOneWidget);
      expect(find.byKey(const ValueKey('wake-offer')), findsNothing);
      expect(offer(), findsOneWidget, reason: 'the step');
    });

    testWidgets('offers it to someone who hid the list in an ordinary build',
        (tester) async {
      push.offerPick.value = true;
      await home(tester, server: false, hidden: true);
      expect(offer(), findsOneWidget);
    });

    testWidgets('says nothing before Home knows what is on it', (tester) async {
      push.offerPick.value = true;
      await home(tester, loaded: false);
      expect(offer(), findsNothing);
      await tester.pumpWidget(const SizedBox());
      await home(tester, extra: [
        friendsLoadStateProvider
            .overrideWith((_) => (loaded: false, error: null)),
      ]);
      expect(offer(), findsNothing);
    });

    testWidgets('"No thanks" is for good', (tester) async {
      push.offerPick.value = true;
      await home(tester);
      await tester.tap(find.text('No thanks'));
      await tester.pump();
      await tester.pump();
      expect(offer(), findsNothing);
      expect(api.settings[kPickDeclinedSetting], '1');
      expect(push.offerPick.value, isFalse);
    });

    for (final (what, seen, conversations) in [
      ('hiding the list over the open step answers it', true, false),
      ('a short list whose next step it is counts too', true, true),
    ]) {
      testWidgets(what, (tester) async {
        push.offerPick.value = true;
        await home(tester, server: false, conversations: conversations);
        expect(offer(), findsOneWidget);
        await tester.tap(find.text('Hide'));
        await tester.pump();
        await tester.pump();
        expect(find.text('Get Set Up'), findsNothing);
        expect(offer(), findsNothing);
        expect(api.settings[kPickDeclinedSetting], seen ? '1' : null);
      });
    }

    testWidgets('hiding a short list that never showed the step answers nothing',
        (tester) async {
      push.offerPick.value = true;
      final c = await home(tester, server: false, conversations: true, extra: [
        homeSetupProvider.overrideWith(_PhraseOpen.new),
      ]);
      expect(find.text('Back up your recovery phrase'), findsOneWidget);
      expect(offer(), findsNothing);
      await tester.tap(find.text('Hide'));
      await tester.pump();
      await tester.pump();
      expect(c.read(homeSetupProvider).hidden, isTrue);
      expect(api.settings.containsKey(kPickDeclinedSetting), isFalse);
      expect(offer(), findsOneWidget, reason: 'seen here for the first time');
    });

    testWidgets('hiding the list once a service works answers nothing',
        (tester) async {
      push.worked.value = true;
      await home(tester, server: false);
      await tester.tap(find.text('Hide'));
      await tester.pump();
      expect(api.settings.containsKey(kPickDeclinedSetting), isFalse);
    });

    const waiting = UnifiedPushStatus(UnifiedPushPhase.active,
        distributor: 'io.heckel.ntfy', waitsForTap: true);
    final item = find.text("ntfy isn't connected yet");

    for (final fdroid in [false, true]) {
      testWidgets(
          'a pick that waits is an item of its own, '
          '${fdroid ? 'F-Droid' : 'ordinary'}', (tester) async {
        push.status.value = waiting;
        await home(tester, fdroid: fdroid);
        expect(item, findsOneWidget);
        expect(find.text('Connect ntfy'), findsOneWidget);

        push.status.value = const UnifiedPushStatus(UnifiedPushPhase.active,
            distributor: 'io.heckel.ntfy');
        await tester.pump();
        await tester.pump();
        expect(item, findsNothing);
      });

      testWidgets(
          'and beside the setup list it shows once, '
          '${fdroid ? 'F-Droid' : 'ordinary'}', (tester) async {
        push.status.value = waiting;
        await home(tester, fdroid: fdroid, server: false);
        expect(find.text('Get Set Up'), findsOneWidget);
        expect(item, fdroid ? findsNothing : findsOneWidget);
        expect(find.text('Connect ntfy'), findsOneWidget,
            reason: fdroid ? 'the step' : "the item's button");
        expect(offer(), findsNothing);
      });
    }

    for (final (what, status) in [
      (
        'silent',
        const UnifiedPushStatus(UnifiedPushPhase.failed,
            distributor: 'io.heckel.ntfy', unanswered: true)
      ),
      (
        'connecting',
        const UnifiedPushStatus(UnifiedPushPhase.registering,
            distributor: 'io.heckel.ntfy', waitsForTap: true)
      ),
      (
        'broken',
        const UnifiedPushStatus(UnifiedPushPhase.failed,
            distributor: 'io.heckel.ntfy')
      ),
    ]) {
      testWidgets('a $what pick is asked for once', (tester) async {
        push.status.value = status;
        push.needsAttention.value = status.phase == UnifiedPushPhase.failed;
        addTearDown(() => push.needsAttention.value = false);
        await home(tester, server: false);
        expect(find.text('Get Set Up'), findsOneWidget);
        expect(find.text('Connect ntfy'),
            what == 'broken' ? findsNothing : findsOneWidget);
        expect(find.text('Pick a wake-up service'),
            what == 'broken' ? findsOneWidget : findsNothing);
        expect(find.text('Notifications are off'), findsNothing);
        expect(item, findsNothing);

        // The list gone, the item asks, and alone too.
        await tester.tap(find.text('Hide'));
        await tester.pump();
        await tester.pump();
        expect(find.text('Pick a wake-up service'), findsNothing);
        expect(find.text('Notifications are off'),
            what == 'connecting' ? findsNothing : findsOneWidget);
        expect(item, what == 'connecting' ? findsOneWidget : findsNothing);
        expect(find.text('Connect ntfy'),
            what == 'broken' ? findsNothing : findsOneWidget);
        expect(api.settings.containsKey(kPickDeclinedSetting), what == 'broken');
      });
    }

    testWidgets('no item before the setup list is known to be there',
        (tester) async {
      push.status.value = waiting;
      await home(tester, server: false, loaded: false);
      expect(item, findsNothing);
      expect(find.text('Connect ntfy'), findsNothing);
    });

    testWidgets('the item says when Google wakes the phone meanwhile',
        (tester) async {
      push.status.value = waiting;
      push.firebaseFallback.value = true;
      addTearDown(() => push.firebaseFallback.value = null);
      await home(tester, fdroid: false);
      expect(item, findsOneWidget);
      expect(find.text('Google wakes this phone until you connect it.'),
          findsOneWidget);
      push.firebaseFallback.value = false;
      await tester.pump();
      await tester.pump();
      expect(
          find.text(
              'Until you connect it, messages may wait until you open Hollow.'),
          findsOneWidget);
    });

    testWidgets("a silent pick's Connect that fails says so", (tester) async {
      final link = Completer<bool>();
      final open = Completer<bool>();
      push.connector = const _Dead();
      addTearDown(() => push.connector = const UnifiedPushConnector());
      await push.use('io.heckel.ntfy');
      push.connector = _Dead(link.future, open.future);
      await tester.pump(kPushAnswerWait);
      await tester.pump(kPushAttentionGrace);
      await home(tester);
      expect(find.text('Notifications are off'), findsOneWidget);
      await tester.tap(find.text('Connect ntfy'));
      await tester.pump();
      expect(find.text('Notifications are off'), findsOneWidget);
      link.complete(false);
      for (var i = 0; i < 3; i++) {
        await tester.pump();
      }
      expect(item, findsOneWidget, reason: 'the same row, connecting');
      open.complete(false);
      await tester.pump();
      await tester.pump();
      expect(find.textContaining("Couldn't reach ntfy."), findsOneWidget);
      push.killForTest();
      await tester.pump(const Duration(seconds: 10));
    });

    testWidgets('hiding the list over that step is no "No thanks"',
        (tester) async {
      push.status.value = waiting;
      await home(tester, server: false);
      await tester.tap(find.text('Hide'));
      await tester.pump();
      await tester.pump();
      expect(api.settings.containsKey(kPickDeclinedSetting), isFalse);
      expect(item, findsOneWidget);
    });

    testWidgets('the item says so when nothing could be connected',
        (tester) async {
      push.connector = const _Dead();
      addTearDown(() => push.connector = const UnifiedPushConnector());
      await push.use('io.heckel.ntfy');
      push.status.value = waiting;
      await home(tester);
      await tester.tap(find.text('Connect ntfy'));
      await tester.pump();
      await tester.pump();
      expect(
          find.text("Couldn't reach ntfy. Check that it's still installed, "
              'then try again.'),
          findsOneWidget);
      push.killForTest();
      await tester.pump(const Duration(seconds: 10));
    });

    testWidgets('comes before the question about news', (tester) async {
      push.offerPick.value = true;
      await home(tester, notices: NoticesChoice.unanswered);
      final news = find.text('Show news and outage notices?');
      expect(news, findsOneWidget);
      expect(tester.getTopLeft(offer()).dy, lessThan(tester.getTopLeft(news).dy));
    });
  });

  testWidgets("the phone's Settings claims no system status with notices off",
      (tester) async {
    for (final (choice, shown) in [
      (NoticesChoice.on, true),
      (NoticesChoice.off, false),
      (NoticesChoice.unanswered, false),
    ]) {
      await tester.pumpWidget(const SizedBox());
      await pump(tester, const MobileSettingsTab(), fdroid: true, extra: [
        noticesChoiceProvider.overrideWith(() => _Choice(choice)),
      ]);
      expect(find.byType(HomeStatusCard),
          shown ? findsOneWidget : findsNothing,
          reason: '$choice');
    }
    await tester.pump(const Duration(seconds: 10));
  });
}

/// A service that never answers, links or opens.
class _Dead extends UnifiedPushConnector {
  const _Dead([this.linked, this.opened]);

  /// The link activity's answer; it closes unlinked at once without one.
  final Future<bool>? linked;

  /// Whether the app opened, refused at once without one.
  final Future<bool>? opened;
  @override
  Future<void> initialize({
    required void Function(PushEndpoint, String) onNewEndpoint,
    required void Function(FailedReason, String) onRegistrationFailed,
    required void Function(String) onUnregistered,
    required void Function(PushMessage, String) onMessage,
  }) async {}
  @override
  Future<String?> getDistributor() async => null;
  @override
  Future<List<String>> getDistributors() async => const ['io.heckel.ntfy'];
  @override
  Future<void> saveDistributor(String distributor) async {}
  @override
  Future<void> register() async {}
  @override
  Future<void> unregister() async {}
  @override
  Future<bool> link(String distributor) async => await linked ?? false;
  @override
  Future<bool> open(String distributor) async => await opened ?? false;
}

class _PhraseOpen extends HomeSetupNotifier {
  @override
  HomeSetupState build() => const HomeSetupState(loaded: true);
}

class _Actions extends DesktopHomeActions {
  const _Actions(this.opened);
  final List<String> opened;
  @override
  bool get touch => true;
  @override
  void openNotificationSettings(BuildContext context) =>
      opened.add('notifications');
}
