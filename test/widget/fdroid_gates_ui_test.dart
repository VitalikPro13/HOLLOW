/// The F-Droid build's surfaces (issue #56), each beside the ordinary build's:
/// no search in KLIPY, FrankerFaceZ or IGDB, texts that stay true without it,
/// the question about news and outage notices, and the wake-up service step.
library;

import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/core/models/showcase_board.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/core/providers/gif_library_provider.dart';
import 'package:hollow/src/core/providers/gif_provider.dart';
import 'package:hollow/src/core/providers/home_setup_provider.dart';
import 'package:hollow/src/core/providers/notices_choice_provider.dart';
import 'package:hollow/src/core/providers/own_gif_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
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
import 'package:hollow/src/ui/shell/home_inbox.dart';
import 'package:hollow/src/ui/shell/system_status_banner.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

class _Api implements RustLibApi {
  final settings = <String, String>{};
  bool writable = true;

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
    api.writable = true;
    UnifiedPushController.supportedForTest = true;
    UnifiedPushController.instance.worked.value = false;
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

    testWidgets('favourites from an ordinary build stay and can be searched',
        (tester) async {
      await pump(tester, picker(),
          fdroid: true,
          seed: (c) =>
              c.read(gifLibraryProvider.notifier).toggleFavorite(_saved));
      await tester.tap(find.text('Favourites'));
      await tester.pump();
      expect(find.text('Powered by KLIPY'), findsOneWidget);
      expect(find.text('Search your GIFs'), findsOneWidget);
      expect(find.bySemanticsLabel(RegExp('Dancing cat')), findsWidgets);

      await tester.enterText(find.byType(EditableText).first, 'dog');
      await tester.pump();
      expect(find.text('No matches'), findsOneWidget);
      await tester.enterText(find.byType(EditableText).first, 'danc');
      await tester.pump();
      expect(find.text('No matches'), findsNothing);
      expect(find.bySemanticsLabel(RegExp('Dancing cat')), findsWidgets);
      await tester.pump(const Duration(seconds: 30));
    });

    testWidgets('a search on Recent filters what is there', (tester) async {
      await pump(tester, picker(),
          fdroid: true,
          seed: (c) => c.read(gifLibraryProvider.notifier).noteUsed(_saved));
      await tester.tap(find.text('Recent'));
      await tester.pump();
      await tester.enterText(find.byType(EditableText).first, 'dog');
      await tester.pump();
      expect(find.text('No matches'), findsOneWidget);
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

    testWidgets('lists made before stay in reach', (tester) async {
      await pump(tester, settings(const ExpressionsSettingsPage()),
          fdroid: true, seed: (c) {
        c.read(expressionsTabProvider.notifier).state = ExpressionsTab.gifs;
        c.read(gifLibraryProvider.notifier).createCollection('Cats');
      });
      expect(find.text('Favourite lists'), findsOneWidget);
      expect(find.text('Cats'), findsOneWidget);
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

    testWidgets('the wake-up step opens Settings, Notifications',
        (tester) async {
      final opened = <String>[];
      await pump(tester, HomeSetupChecklist(actions: _Actions(opened)),
          fdroid: true);
      await tester.tap(find.text('Pick a service'));
      expect(opened, ['notifications']);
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

class _Actions extends DesktopHomeActions {
  const _Actions(this.opened);
  final List<String> opened;
  @override
  void openNotificationSettings(BuildContext context) =>
      opened.add('notifications');
}
