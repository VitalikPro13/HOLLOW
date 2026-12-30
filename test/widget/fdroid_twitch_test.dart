/// The F-Droid build has no Twitch (issue #56): nothing in it asks Twitch or the
/// shop that vouches for it, not even over a connection an ordinary build left
/// behind. Each surface stands beside the ordinary build's, which keeps it all.
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/core/models/pending_join_info.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/core/services/pending_join_ffi.dart';
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/twitch.dart' as twitch_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/dialogs/twitch_join_dialog.dart';
import 'package:hollow/src/ui/server_settings/pages/access_page.dart';
import 'package:hollow/src/ui/settings/pages/profile_page.dart';
import 'package:hollow/src/ui/settings/settings_place.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Every Twitch call the app makes, by name. Reading or dropping what is saved
/// here asks nobody; every other one is a request.
class _Api implements RustLibApi {
  final asked = <String>[];
  final writes = <String, String>{};
  bool connected = false;

  /// The verified mark on our own profile.
  bool marked = false;

  List<String> get requests => [
        for (final a in asked)
          if (!const {'connected', 'name', 'id', 'disconnect'}.contains(a)) a,
      ];

  @override
  Future<bool> crateApiTwitchTwitchIsConnected() async {
    asked.add('connected');
    return connected;
  }

  @override
  Future<String?> crateApiTwitchTwitchGetUsername() async {
    asked.add('name');
    return connected ? 'somestreamer' : null;
  }

  @override
  Future<String?> crateApiTwitchTwitchGetUserId() async {
    asked.add('id');
    return connected ? '12345' : null;
  }

  @override
  Future<void> crateApiTwitchTwitchDisconnect() async {
    asked.add('disconnect');
    connected = false;
    marked = false;
  }

  @override
  Future<twitch_api.TwitchDeviceFlowResult>
      crateApiTwitchTwitchStartDeviceFlow() async {
    asked.add('device flow');
    throw StateError('offline');
  }

  @override
  Future<bool> crateApiTwitchTwitchEnsureToken() async {
    asked.add('token');
    return true;
  }

  @override
  Future<String> crateApiTwitchTwitchVerifyFollow(
      {required String broadcasterId}) {
    asked.add('follow');
    return Completer<String>().future;
  }

  @override
  Future<List<storage_api.UserProfile>>
      crateApiStorageGetAllProfilesLight() async => [_me(marked)];

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      null;

  @override
  Future<void> crateApiCrdtUpdateServerSetting(
      {required String serverId,
      required String key,
      required String value}) async {
    writes[key] = value;
  }

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

final _api = _Api();

storage_api.UserProfile _me(bool marked) {
  final period =
      DateTime.now().toUtc().millisecondsSinceEpoch ~/ 1000 ~/ 86400 ~/ 90;
  return storage_api.UserProfile(
    peerId: kLocalPeerId,
    displayName: 'Mira',
    status: '',
    aboutMe: '',
    updatedAt: 0,
    twitchUsername: '',
    showcaseBoard: '',
    avatarFrame: '',
    avatarAnim: '',
    bannerAnim: '',
    supportCreds: marked
        ? '[{"t":3,"item":"${'a' * 64}","period":$period,'
            '"parts":["12345","somestreamer"],"badge":false}]'
        : '',
    nameColor: '',
    background: '',
  );
}

class _Profiles extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() =>
      {kLocalPeerId: _me(_api.marked)};
}

class _Joins implements PendingJoinBackend {
  final given = <String>[];

  @override
  Future<List<PendingJoinInfo>> list() async => const [];
  @override
  Future<void> discard(String serverId) async => given.add(serverId);
  @override
  Future<void> retry(String serverId) async {}
}

const _sid = kServerId1;
const _twitchKeys = {
  'twitch_verification_enabled': 'true',
  'twitch_channel_name': 'somestreamer',
  'twitch_channel_id': '1234567',
  'twitch_min_follow_days': '30',
  'twitch_require_sub': 'false',
  'twitch_owner_verify': 'true',
};

void main() {
  setUpAll(() => RustLib.initMock(api: _api));
  late _Joins joins;
  setUp(() {
    _api
      ..asked.clear()
      ..writes.clear()
      ..connected = false
      ..marked = false;
    final before = pendingJoinBackend;
    pendingJoinBackend = joins = _Joins();
    addTearDown(() => pendingJoinBackend = before);
  });

  Future<ProviderContainer> pump(
    WidgetTester tester,
    Widget child, {
    required bool fdroid,
    List<Override> extra = const [],
    double width = 400,
  }) async {
    tester.view.physicalSize = Size(width, 2600);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      key: UniqueKey(),
      overrides: hollowTestOverrides(extra: [
        twitchAvailableProvider.overrideWithValue(!fdroid),
        profileProvider.overrideWith(_Profiles.new),
        ...extra,
      ]),
      child: MaterialApp(
        navigatorKey: hollowNavigatorKey,
        theme: HollowThemeData.dark(),
        home: Scaffold(body: SingleChildScrollView(child: child)),
      ),
    ));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
    return ProviderScope.containerOf(tester.element(find.byType(Scaffold)));
  }

  /// Runs [body] for the F-Droid build and for every other one.
  void both(String name, Future<void> Function(WidgetTester, bool fdroid) body) {
    for (final fdroid in [true, false]) {
      testWidgets('$name (${fdroid ? 'F-Droid' : 'ordinary'})', (tester) async {
        await body(tester, fdroid);
        await tester.pumpWidget(const SizedBox());
        await tester.pump(const Duration(seconds: 30));
        if (fdroid) expect(_api.requests, isEmpty, reason: 'no request, ever');
      });
    }
  }

  group('Settings, Profile', () {
    const page = ProfileSettingsPage();

    both('offers no connection where there is none', (tester, fdroid) async {
      await pump(tester, page, fdroid: fdroid);
      expect(find.text('Presence'), findsOneWidget, reason: 'control');
      final other = fdroid ? findsNothing : findsOneWidget;
      expect(find.text('Connections'), other);
      expect(find.text('Twitch'), other);
      expect(find.text('Connect'), other);
      expect(find.text('Disconnect'), findsNothing);
    });

    for (final (what, connected, marked, line) in [
      ('a connection', true, false, 'Connected as somestreamer'),
      ('a verified mark', false, true, 'Verified as somestreamer'),
      ('both', true, true, 'Verified as somestreamer'),
    ]) {
      testWidgets('$what left by an ordinary build can only be disconnected',
          (tester) async {
        _api
          ..connected = connected
          ..marked = marked;
        await pump(tester, page, fdroid: true);
        expect(find.text('Connections'), findsOneWidget);
        expect(find.text(line), findsOneWidget);
        expect(find.text('Verify'), findsNothing);
        expect(find.text('Connect'), findsNothing);

        await tester.tap(find.text('Disconnect'));
        await tester.pump();
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 100));
        expect(_api.asked, contains('disconnect'));
        expect(find.text('Twitch disconnected'), findsOneWidget);
        expect(find.text('Connections'), findsNothing, reason: 'nothing left');
        expect(_api.requests, isEmpty);
        await tester.pump(const Duration(seconds: 30));
      });
    }

    testWidgets('the ordinary build still offers Verify on a bare connection',
        (tester) async {
      _api.connected = true;
      await pump(tester, page, fdroid: false);
      expect(find.text('Connected as somestreamer, not verified yet'),
          findsOneWidget);
      expect(find.text('Verify'), findsOneWidget);
      await tester.tap(find.text('Disconnect'));
      await tester.pump(const Duration(milliseconds: 200));
      expect(find.text('Connect'), findsOneWidget, reason: 'the row stays');
      await tester.pump(const Duration(seconds: 30));
    });

    for (final (what, fdroid, connected, found) in [
      ('ordinary', false, false, true),
      ('F-Droid, nothing left', true, false, false),
      ('F-Droid, a connection left', true, true, true),
    ]) {
      testWidgets('search finds the row where it is ($what)', (tester) async {
        _api.connected = connected;
        await pump(tester,
            const SizedBox(width: 1100, height: 900, child: SettingsPlace()),
            fdroid: fdroid, width: 1100);
        await tester.enterText(find.byType(EditableText).first, 'twitch');
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 100));
        expect(find.text('Results'), findsOneWidget);
        expect(find.text('Twitch'), found ? findsOneWidget : findsNothing);
        await tester.pump(const Duration(seconds: 30));
      });
    }
  });

  group('a server that checks new members on Twitch', () {
    const asks = 'twitch_required:1234567:somestreamer:Stream: Team:30:false';
    const refuses = 'twitch_failed:somestreamer:Stream Team:You follow too late';

    Future<ProviderContainer> hear(WidgetTester tester, String reason,
        {required bool fdroid}) async {
      _api.connected = true;
      final c = await pump(tester, const SizedBox(), fdroid: fdroid);
      c.read(eventStreamProvider.notifier).debugDispatch(
          NetworkEvent.twitchJoinRejected(serverId: _sid, reason: reason));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      return c;
    }

    both('says where it can be joined', (tester, fdroid) async {
      await hear(tester, asks, fdroid: fdroid);
      expect(find.byType(HollowDialog), findsOneWidget);
      expect(find.text(kTwitchElsewhereText),
          fdroid ? findsOneWidget : findsNothing);
      if (fdroid) {
        expect(find.text("Couldn't join Stream: Team"), findsOneWidget,
            reason: 'the whole name');
        expect(joins.given, [_sid], reason: 'the ask ends as it opens');
        await tester.tap(find.bySemanticsLabel('Close').last);
        await tester.pumpAndSettle();
        expect(find.byType(HollowDialog), findsNothing);
        expect(joins.given, [_sid], reason: 'and only once');
      } else {
        expect(_api.requests, contains('follow'), reason: 'control');
        expect(joins.given, isEmpty, reason: 'its question stays open');
      }
    });

    both('never opens the Twitch flow on a refusal', (tester, fdroid) async {
      await hear(tester, refuses, fdroid: fdroid);
      expect(find.text(kTwitchElsewhereText),
          fdroid ? findsOneWidget : findsNothing);
      expect(find.text('You follow too late'),
          fdroid ? findsNothing : findsOneWidget);
      expect(find.text("Couldn't join Stream Team"), findsOneWidget);
      expect(find.text('Try again'), findsNothing);
      expect(joins.given, fdroid ? [_sid] : isEmpty);
    });

    both('an owner who is away opens no dialog', (tester, fdroid) async {
      await hear(tester, 'twitch_owner_offline:Stream Team', fdroid: fdroid);
      expect(find.byType(HollowDialog), findsNothing);
      expect(find.textContaining('is offline'), findsOneWidget);
    });

    test('its name is read whole, and a reason without one names none', () {
      expect(twitchReasonServerName(asks), 'Stream: Team');
      expect(twitchReasonServerName(refuses), 'Stream Team');
      expect(twitchReasonServerName('twitch_failed:a:Stream: Team:You are late'),
          'Stream: Team');
      expect(twitchReasonServerName('twitch_required:1:a'), '');
      expect(twitchReasonServerName('twitch_failed:a'), '');
    });

    testWidgets('a server without a name is still a sentence', (tester) async {
      await hear(tester, 'twitch_required:1:a::0:false', fdroid: true);
      expect(find.text("Couldn't join this server"), findsOneWidget);
      await tester.pump(const Duration(seconds: 30));
    });
  });

  group('Server settings, Access', () {
    Future<void> access(WidgetTester tester,
        {required bool fdroid, Map<String, String> values = _twitchKeys}) async {
      await pump(tester, const AccessPage(serverId: _sid),
          fdroid: fdroid,
          extra: [
            myRoleProvider.overrideWith((ref, _) async => 'owner'),
            myPermissionsProvider.overrideWith((ref, _) async => Permission.all),
            serverSettingProvider
                .overrideWith((ref, arg) async => values[arg.key] ?? ''),
            serverCapacityProvider.overrideWith((ref, _) => null),
            serverMembersProvider.overrideWith((ref, _) async => const []),
          ]);
      await tester.pump(const Duration(milliseconds: 100));
      expect(find.text('Private server'), findsOneWidget, reason: 'loaded');
    }

    Finder toggle(String label) => find.byWidgetPredicate(
        (w) => w is HollowToggle && w.semanticLabel == label);
    const section = 'Twitch verification';

    both('has no Twitch section where nothing is checked',
        (tester, fdroid) async {
      await access(tester, fdroid: fdroid, values: const {});
      expect(find.text(section), fdroid ? findsNothing : findsOneWidget);
    });

    both('tells what is on, and only the ordinary build changes it',
        (tester, fdroid) async {
      await access(tester, fdroid: fdroid);
      expect(find.text(section), findsOneWidget);
      final other = fdroid ? findsNothing : findsOneWidget;
      expect(toggle('Check join requests against Twitch'), other);
      expect(toggle('Subscribers only'), other);
      expect(toggle('Only I accept requests'), other);
      expect(find.text('Change'), other);
      expect(find.text('Followed for at least'), other);
      expect(
          find.text('Only people who have followed somestreamer for at least '
              '30 days can join. You can change this in Hollow on a computer.'),
          fdroid ? findsOneWidget : findsNothing);
      expect(find.text('Only the owner accepts requests'),
          fdroid ? findsOneWidget : findsNothing);
      expect(find.text('Requests wait until the owner is online'),
          fdroid ? findsOneWidget : findsNothing);
    });

    testWidgets('says subscribers, and an id where there is no name',
        (tester) async {
      await access(tester, fdroid: true, values: {
        ..._twitchKeys,
        'twitch_require_sub': 'true',
        'twitch_channel_name': '',
        'twitch_min_follow_days': '0',
        'twitch_owner_verify': 'false',
      });
      expect(find.textContaining('Only subscribers of 1234567 can join.'),
          findsOneWidget);
      expect(find.text('Only the owner accepts requests'), findsNothing);
    });

    for (final (days, sub, who) in [
      ('0', 'false', 'Only followers of somestreamer can join.'),
      ('7', 'false',
          'Only people who have followed somestreamer for at least 7 days can '
              'join.'),
      ('1', 'false',
          'Only people who have followed somestreamer for at least 1 day can '
              'join.'),
      ('30', 'true',
          'Only subscribers who have followed somestreamer for at least 30 days '
              'can join.'),
    ]) {
      testWidgets('says how long, $days days, subscribers $sub',
          (tester) async {
        await access(tester, fdroid: true, values: {
          ..._twitchKeys,
          'twitch_min_follow_days': days,
          'twitch_require_sub': sub,
        });
        expect(
            find.text('$who You can change this in Hollow on a computer.'),
            findsOneWidget);
      });
    }

    both('leaves every Twitch setting alone when others are saved',
        (tester, fdroid) async {
      await access(tester, fdroid: fdroid);
      for (final label in ['Private server', 'NSFW server', 'Offline catch-up']) {
        await tester.tap(toggle(label));
        await tester.pump(const Duration(milliseconds: 100));
      }
      expect(_api.writes.keys, {'is_private', 'is_nsfw', 'relay_catchup_secs'});
    });
  });
}
