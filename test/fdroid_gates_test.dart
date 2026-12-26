/// What the F-Droid build leaves out (issue #56), below the widgets: the shop
/// verdict, the 18+ mode, the online catalogues, the update check and the
/// feeds nobody agreed to yet. The last group holds the source to it, so a
/// gated surface cannot come back through a new call.
library;

import 'dart:async';
import 'dart:io';

import 'package:fake_async/fake_async.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/core/providers/gif_provider.dart';
import 'package:hollow/src/core/providers/news_provider.dart';
import 'package:hollow/src/core/providers/notices_choice_provider.dart';
import 'package:hollow/src/core/providers/status_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
import 'package:hollow/src/core/providers/updater_provider.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/core/version_compare.dart';
import 'package:hollow/src/rust/api/gifs.dart' as gifs_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/ui/settings/settings_catalog.dart';
import 'package:hollow/src/ui/settings/settings_place.dart'
    show settingsSearchHits;

const _page =
    gifs_api.GifPage(items: [], page: 1, hasNext: false, backoffUntil: 0);

/// Every request the catalogues and the updater make, by name.
class _Api implements RustLibApi {
  final asked = <String>[];
  final settings = <String, String>{};
  bool readable = true;
  bool writable = true;

  @override
  Future<gifs_api.GifPage> crateApiGifsGifTrending(
      {required int page, required String rating}) async {
    asked.add('gif trending');
    return _page;
  }

  @override
  Future<gifs_api.GifPage> crateApiGifsGifSearch(
      {required String query,
      required int page,
      required String rating}) async {
    asked.add('gif search');
    return _page;
  }

  @override
  Future<List<String>> crateApiGifsGifCategories() async {
    asked.add('gif categories');
    return const [];
  }

  @override
  Future<gifs_api.GifPage> crateApiStickersStickerTrending(
      {required int page, required String rating}) async {
    asked.add('sticker trending');
    return _page;
  }

  @override
  Future<String> crateApiUpdaterFetchVersionManifest(
      {required String manifestUrl}) async {
    asked.add('manifest');
    return '{"latest":"0.1.0","versions":[]}';
  }

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    if (!readable) throw StateError('store closed');
    return settings[key];
  }

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    if (!writable) throw StateError('store closed');
    settings[key] = value;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

String _status(int issued) => '{"issued":$issued,"notices":[{"id":"n",'
    '"level":"critical","title":"Relay down","message":"Back soon",'
    '"audience":"all","expires":"2099-01-01T00:00:00Z"}]}';
const _news = '[{"id":"p","date":"2026-12-26","title":"Post","body":"Text"}]';

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.asked.clear();
    api.settings.clear();
    api.readable = true;
    api.writable = true;
  });
  tearDown(() => updaterPlatformOverride = null);

  group('the shop and 18+ servers', () {
    Future<bool> shop(String platform, String? installer,
            {bool fdroid = false, bool store = false}) =>
        ShopAvailability.verdict(
          storeBuild: store,
          fdroidBuild: fdroid,
          platform: platform,
          androidInstaller: () async => installer,
        );

    test('the F-Droid build has no shop, whoever installed it', () async {
      for (final by in [null, 'org.fdroid.fdroid', 'com.android.shell']) {
        expect(await shop('android', by, fdroid: true), isFalse);
      }
    });

    test('every other build keeps its verdict', () async {
      expect(await shop('android', null), isTrue);
      expect(await shop('android', 'org.fdroid.fdroid'), isTrue);
      expect(await shop('android', 'com.android.vending'), isFalse);
      expect(await shop('android', null, store: true), isFalse);
      expect(await shop('ios', null), isFalse);
      expect(await shop('windows', null), isTrue);
    });

    test('no shop does not make F-Droid a store install', () {
      AgeGateMode mode(String platform, {required bool shop, bool fdroid = false}) =>
          AgeGate.modeFor(platform: platform, shop: shop, fdroidBuild: fdroid);
      expect(mode('android', shop: false, fdroid: true), AgeGateMode.phoneLocal);
      expect(mode('android', shop: true), AgeGateMode.phoneLocal);
      expect(mode('android', shop: false), AgeGateMode.phoneRemote);
      expect(mode('ios', shop: false, fdroid: true), AgeGateMode.phoneRemote);
      expect(mode('linux', shop: true), AgeGateMode.desktop);
    });
  });

  group('the online catalogues', () {
    ProviderContainer container({required bool online}) {
      final c = ProviderContainer(
          overrides: [onlineCatalogsProvider.overrideWithValue(online)]);
      addTearDown(c.dispose);
      return c;
    }

    Future<void> useAll(ProviderContainer c) async {
      final gifs = c.read(gifCatalogProvider);
      gifs.prefetchTrending('pg-13');
      expect((await gifs.page('', 1, 'pg-13')).items, isEmpty);
      expect((await gifs.page('cat', 1, 'pg-13')).items, isEmpty);
      expect(await gifs.categories(), isEmpty);
      final stickers = c.read(stickerCatalogProvider);
      expect((await stickers.page('', 1, 'pg-13')).items, isEmpty);
      await pumpEventQueue();
    }

    test('without them nothing is asked, the warm-up at launch included',
        () async {
      await useAll(container(online: false));
      expect(api.asked, isEmpty);
    });

    test('with them each is asked', () async {
      await useAll(container(online: true));
      expect(api.asked.toSet(),
          {'gif trending', 'gif search', 'gif categories', 'sticker trending'});
    });
  });

  group('the update check', () {
    ProviderContainer container() {
      final c = ProviderContainer(overrides: [
        runningReleaseProvider.overrideWithValue(ReleaseId.of('0.16.0', 2)!),
      ]);
      addTearDown(c.dispose);
      return c;
    }

    test('never runs on Android, which still knows its own version', () async {
      updaterPlatformOverride = 'android';
      final c = container();
      await c.read(updaterProvider.notifier).checkForUpdates();
      await c.read(updaterProvider.notifier).checkForUpdates(background: true);
      expect(api.asked, isEmpty);
      final state = c.read(updaterProvider);
      expect(state.currentDisplay, '0.16.0+2');
      expect(state.status, UpdateStatus.idle);
    });

    test('runs on a desktop as before', () async {
      updaterPlatformOverride = 'linux';
      final c = container();
      await c.read(updaterProvider.notifier).checkForUpdates();
      expect(api.asked, ['manifest']);
    });
  });

  group('news and outage notices', () {
    late List<String> feeds;

    /// While set, answers wait for it.
    Completer<void>? held;

    ProviderContainer container({required bool askFirst}) {
      feeds = [];
      held = null;
      updaterPlatformOverride = 'android';
      final c = ProviderContainer(overrides: [
        noticesAskFirstProvider.overrideWithValue(askFirst),
        runningReleaseProvider.overrideWithValue(ReleaseId.of('0.16.0')!),
        signedFeedFetchProvider.overrideWithValue((url, feed) async {
          feeds.add(feed);
          if (held != null) await held!.future;
          return feed == 'news' ? _news : _status(1000);
        }),
        statusFeedEnvProvider.overrideWithValue(StatusFeedEnv(
          load: (_) async => null,
          save: (_, _) async {},
          now: () => DateTime.utc(2026, 12, 26),
          platform: 'android',
        )),
      ]);
      c.listen(statusProvider, (_, _) {});
      c.listen(newsProvider, (_, _) {});
      return c;
    }

    void run(void Function(FakeAsync async) body) => fakeAsync((async) {
          body(async);
          async.flushMicrotasks();
        });

    const hour = Duration(hours: 1);

    void start(ProviderContainer c, FakeAsync async) {
      c.read(noticesChoiceProvider.notifier).load();
      c.read(statusProvider.notifier).loadDismissed();
      async.flushMicrotasks();
    }

    test('F-Droid: no request and no timer until the person says yes', () {
      run((async) {
        final c = container(askFirst: true);
        async.flushMicrotasks();
        expect(c.read(noticesChoiceProvider), NoticesChoice.unread);
        expect(async.periodicTimerCount, 0, reason: 'before the answer is read');
        start(c, async);
        expect(c.read(noticesChoiceProvider), NoticesChoice.unanswered);
        expect(async.periodicTimerCount, 0);
        async.elapse(hour);
        c.read(statusProvider.notifier).refresh();
        c.read(newsProvider.notifier).refresh();
        async.flushMicrotasks();
        expect(feeds, isEmpty);
        c.dispose();
      });
    });

    test('yes fetches at once, keeps polling and outlives a restart', () {
      run((async) {
        final c = container(askFirst: true);
        start(c, async);
        c.read(noticesChoiceProvider.notifier).choose(true);
        async.flushMicrotasks();
        expect(feeds, unorderedEquals(['status', 'news']));
        expect(c.read(statusProvider).showBanner, isTrue);
        expect(c.read(newsProvider).posts, hasLength(1));
        async.elapse(const Duration(seconds: 61));
        expect(feeds.where((f) => f == 'status'), hasLength(2));
        c.dispose();

        final next = container(askFirst: true);
        start(next, async);
        expect(feeds, unorderedEquals(['status', 'news']));
        next.dispose();
      });
    });

    test('off clears what is shown and stops the timer, for good', () {
      run((async) {
        final c = container(askFirst: true);
        start(c, async);
        c.read(noticesChoiceProvider.notifier).choose(true);
        async.flushMicrotasks();
        feeds.clear();
        c.read(noticesChoiceProvider.notifier).choose(false);
        async.flushMicrotasks();
        expect(c.read(statusProvider).notices, isEmpty);
        expect(c.read(newsProvider).posts, isEmpty);
        expect(async.periodicTimerCount, 0);
        async.elapse(hour);
        expect(feeds, isEmpty);
        c.dispose();

        final next = container(askFirst: true);
        start(next, async);
        expect(next.read(noticesChoiceProvider), NoticesChoice.off);
        async.elapse(hour);
        expect(feeds, isEmpty);
        next.dispose();
      });
    });

    test('an answer that lands after off shows nothing', () {
      run((async) {
        final c = container(askFirst: true);
        start(c, async);
        held = Completer<void>();
        c.read(noticesChoiceProvider.notifier).choose(true);
        async.flushMicrotasks();
        expect(feeds, hasLength(2));
        c.read(noticesChoiceProvider.notifier).choose(false);
        async.flushMicrotasks();
        held!.complete();
        async.flushMicrotasks();
        expect(c.read(statusProvider).notices, isEmpty);
        expect(c.read(newsProvider).posts, isEmpty);
        expect(c.read(newsProvider).hasFetched, isFalse);
        c.dispose();
      });
    });

    test('an answer that cannot be read asks nothing and fetches nothing', () {
      run((async) {
        api.readable = false;
        final c = container(askFirst: true);
        start(c, async);
        expect(c.read(noticesChoiceProvider), NoticesChoice.unread);
        async.elapse(hour);
        expect(feeds, isEmpty);
        c.dispose();
      });
    });

    test('a no holds when it cannot be saved, a yes does not', () {
      run((async) {
        final c = container(askFirst: true);
        start(c, async);
        api.writable = false;
        final choice = c.read(noticesChoiceProvider.notifier);
        var failed = 0;
        choice.choose(true).catchError((_) => failed++);
        async.flushMicrotasks();
        expect(c.read(noticesChoiceProvider), NoticesChoice.unanswered);
        expect(feeds, isEmpty);
        choice.choose(false).catchError((_) => failed++);
        async.flushMicrotasks();
        expect(c.read(noticesChoiceProvider), NoticesChoice.off);
        expect(failed, 2, reason: 'the caller says so');
        c.dispose();
      });
    });

    test('every other build fetches from the start and is never asked', () {
      run((async) {
        final c = container(askFirst: false);
        async.flushMicrotasks();
        expect(feeds, unorderedEquals(['status', 'news']));
        start(c, async);
        expect(c.read(noticesChoiceProvider), NoticesChoice.on);
        expect(c.read(statusProvider).showBanner, isTrue);
        async.elapse(const Duration(seconds: 61));
        expect(feeds.where((f) => f == 'status'), hasLength(2));
        c.dispose();
      });
    });
  });

  group('the source', () {
    String read(String path) =>
        File(path).readAsStringSync().replaceAll('\r\n', '\n');

    /// Every app file that calls one of [calls], the generated bridge aside.
    Set<String> callers(List<String> calls) {
      final re = RegExp('\\b(?:${calls.join('|')})\\(');
      return {
        for (final f in Directory('lib').listSync(recursive: true))
          if (f is File &&
              f.path.endsWith('.dart') &&
              !f.path.replaceAll(r'\', '/').startsWith('lib/src/rust/') &&
              re.hasMatch(f.readAsStringSync()))
            f.path.replaceAll(r'\', '/'),
      };
    }

    test('one flag decides it all', () {
      expect(kFdroidBuild, const bool.fromEnvironment('HOLLOW_FDROID'));
      final c = ProviderContainer();
      addTearDown(c.dispose);
      expect(c.read(onlineCatalogsProvider), !kFdroidBuild);
      expect(c.read(twitchAvailableProvider), !kFdroidBuild);
      expect(c.read(noticesAskFirstProvider), kFdroidBuild);
      for (final (path, line) in [
        ('lib/src/core/shop_availability.dart', 'fdroidBuild: kFdroidBuild,'),
        ('lib/src/core/age_gate.dart', 'fdroidBuild: kFdroidBuild,'),
      ]) {
        expect(read(path), contains(line), reason: path);
      }
    });

    // A new caller of any of these is a new way past the gate: give it the
    // same one, then list it.
    for (final (what, calls, files) in [
      (
        'a KLIPY search',
        ['gifSearch', 'gifTrending', 'gifCategories'],
        {'lib/src/core/providers/gif_provider.dart'},
      ),
      (
        'a KLIPY sticker search',
        ['stickerSearch', 'stickerTrending', 'stickerCategories'],
        {'lib/src/core/providers/sticker_provider.dart'},
      ),
      (
        'an FFZ request',
        ['ffzSearch', 'ffzCurated', 'ffzGlobal', 'ffzImportEmote'],
        {'lib/src/ui/chat/emoji_picker.dart'},
      ),
      (
        'a game search',
        ['showcaseGameSearch'],
        {'lib/src/ui/dialogs/showcase_editor_search.dart'},
      ),
    ]) {
      test('$what starts only behind onlineCatalogsProvider', () {
        expect(callers(calls), files);
        for (final f in files) {
          expect(read(f), contains('onlineCatalogsProvider'), reason: f);
        }
      });
    }

    // Twitch, and the shop that vouches for what it says. Each entry is a call or
    // a widget that leads to one, and what stands before it in its one place.
    const access = 'lib/src/ui/server_settings/pages/access_page.dart';
    const join = 'lib/src/ui/dialogs/twitch_join_dialog.dart';
    const code = 'lib/src/ui/dialogs/twitch_device_code_dialog.dart';
    const row = 'lib/src/ui/settings/profile_section.dart';
    const events = 'lib/src/core/providers/event_provider.dart';
    const shell = 'lib/src/ui/shell/hollow_shell.dart';
    const twitch = 'lib/src/core/providers/twitch_provider.dart';

    test('Twitch is called from known places only', () {
      for (final (call, files) in [
        ('twitchStartDeviceFlow', {join, code}),
        ('twitchPollForToken', {join, code}),
        ('twitchEnsureToken', {join}),
        ('twitchVerifyFollow', {join}),
        ('twitchGenerateProof', <String>{}),
        ('twitchVerifyOwner', {twitch}),
        ('twitchMaintainOwnerCredential', {shell}),
        ('twitchLookupChannel', {access}),
        // Saved on this device, no request.
        ('twitchGetUserId', {twitch, access}),
        ('twitchGetUsername', {twitch, access}),
        ('twitchIsConnected', {twitch, join}),
        ('twitchDisconnect', {twitch}),
      ]) {
        expect(callers([call]), files, reason: call);
      }
      // A call taken from the bridge's own object, or a new one with no line here.
      final bridge = read('lib/src/rust/api/twitch.dart');
      expect(RegExp(r'^Future<.*?> (twitch\w+)\(', multiLine: true)
          .allMatches(bridge), hasLength(12));
      expect(callers(['crateApiTwitch\\w+']), isEmpty);
    });

    test('what leads to Twitch opens only behind twitchAvailableProvider', () {
      expect(callers(['showTwitchJoinDialog']), {events, join});
      expect(callers(['showTwitchDeviceCodeDialog']), {row, code});
      expect(callers(['TwitchDeviceCodeDialog']), {code});
      expect(callers(['TwitchChannelDialog']), {access});
      expect(callers(['TwitchConnectionRow']),
          {row, 'lib/src/ui/settings/pages/profile_page.dart'});
      expect(callers(['verifyOwner']), {row, twitch});
      expect(
          read(shell),
          contains('if (ref.read(twitchAvailableProvider)) {\n'
              '      twitch_api.twitchMaintainOwnerCredential()'));
      expect(
          read(access),
          contains('if (ref.watch(twitchAvailableProvider))\n'
              '          SettingsSection(\n'
              "            title: 'Twitch verification',"));
      final heard = read(events);
      expect(heard.indexOf('showTwitchElsewhereDialog(\n'),
          lessThan(heard.indexOf('showTwitchJoinDialog(\n')));
      expect(heard, contains('if (!ref.read(twitchAvailableProvider) &&'));
      expect(read(row), contains('_connected || !available'));
    });

    test('games are fetched only for a pick from that search', () {
      expect(callers(['bakeGame']), {
        'lib/src/ui/dialogs/showcase_editor_draft.dart',
        'lib/src/ui/dialogs/showcase_editor_blocks.dart',
      });
      expect(callers(['GameSearchPanel']),
          {'lib/src/ui/dialogs/showcase_editor_search.dart'});
      expect(
          'if (!canFindGames(context)) return null;'
              .allMatches(read('lib/src/ui/dialogs/showcase_editor_search.dart')),
          hasLength(2));
    });

    test('anonlisten.com feeds are asked for in two places, both gated', () {
      expect(callers(['fetchSignedFeed', 'fetchVersionManifest']),
          {'lib/src/core/providers/updater_provider.dart'});
      final users = {
        for (final f in Directory('lib').listSync(recursive: true))
          if (f is File &&
              f.path.endsWith('.dart') &&
              f.readAsStringSync().contains('signedFeedFetchProvider'))
            f.path.replaceAll(r'\', '/'),
      };
      expect(users, {
        'lib/src/core/providers/updater_provider.dart',
        'lib/src/core/providers/status_provider.dart',
        'lib/src/core/providers/news_provider.dart',
      });
    });

    test('the shell reads the answer before the notices are let through', () {
      final shell = read('lib/src/ui/shell/hollow_shell.dart');
      final answer = shell.indexOf('noticesChoiceProvider.notifier).load()');
      expect(answer, isNonNegative);
      expect(shell.indexOf('statusProvider.notifier).loadDismissed()'),
          greaterThan(answer));
      final worked = shell.indexOf('UnifiedPushController.instance.loadWorked()');
      expect(worked, isNonNegative);
      expect(shell.indexOf('.read(homeSetupProvider.notifier)', worked),
          greaterThan(worked));
    });

    test('settings search finds only rows this build has', () {
      List<String> hits(String q, Set<OnlineRow> online) => [
            for (final e in settingsSearchHits(q, AgeGateMode.phoneLocal,
                online: online))
              e.label,
          ];
      for (final (label, row) in [
        ('Twitch', OnlineRow.twitch),
        ('GIF rating', OnlineRow.gifSearch),
        ('Play GIFs automatically', OnlineRow.gifSearch),
        ('Your own KLIPY key', OnlineRow.gifSearch),
      ]) {
        expect(hits(label, {row}), [label]);
        expect(hits(label, {...OnlineRow.values}..remove(row)), isEmpty,
            reason: label);
      }
    });
  });
}
