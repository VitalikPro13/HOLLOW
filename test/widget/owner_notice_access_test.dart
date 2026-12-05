import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/owner_notice_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/mobile_server_settings_route.dart';
import 'package:hollow/src/ui/server_settings/pages/access_page.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

// The owner's notices on Access (HOL-SEC-260, HOL-SEC-264): Rust says joins
// wait over the daily limit for new members, or that a fresh saved copy of the
// server no longer fits. Owner only, one at a time after paused invite links,
// beside the owner-only `fresh_member_pace` field (1 to 5000, blank = 500).

const _sid = kServerId1;
const _paceRow = 'New members per day';

class _Api implements RustLibApi {
  bool paused = false;
  int resets = 0;
  final writes = <String, String>{};

  @override
  Future<crdt_api.InviteLinkFfi?> crateApiCrdtInviteLink(
          {required String serverId}) async =>
      crdt_api.InviteLinkFfi(
          ours: true, paused: paused, key: paused ? null : 'K' * 43);

  @override
  Future<crdt_api.InviteResetFfi> crateApiCrdtResetServerInviteLink(
      {required String serverId}) async {
    resets++;
    return const crdt_api.InviteResetFfi(startsAtMs: null);
  }

  @override
  Future<void> crateApiCrdtUpdateServerSetting(
      {required String serverId,
      required String key,
      required String value}) async {
    writes[key] = value;
  }

  @override
  String? crateApiCrdtServerInviteKey({required String serverId}) => 'K' * 43;

  @override
  String? crateApiCrdtServerInviteOwner({required String serverId}) => null;

  @override
  String? crateApiCrdtServerHomeRelay({required String serverId}) => null;

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

final _api = _Api();

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => {_sid: testServers[_sid]!};
}

class _Notices extends OwnerNoticeNotifier {
  final Set<OwnerNotice> start;
  _Notices(this.start);
  @override
  Map<String, Set<OwnerNotice>> build() =>
      start.isEmpty ? const {} : {_sid: start};
}

Future<ProviderContainer> _pump(
  WidgetTester tester, {
  String role = 'owner',
  Set<OwnerNotice> notices = const {OwnerNotice.joinsWaiting},
  String storedPace = '',
  bool phone = false,
}) async {
  tester.view.physicalSize = phone ? const Size(390, 844) : const Size(1200, 2400);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final container = ProviderContainer(
      overrides: hollowTestOverrides(extra: [
    serverListProvider.overrideWith(_Servers.new),
    myRoleProvider.overrideWith((ref, _) async => role),
    myPermissionsProvider.overrideWith((ref, _) async => Permission.all),
    serverSettingProvider.overrideWith((ref, arg) async =>
        arg.key == 'fresh_member_pace' ? storedPace : ''),
    serverCapacityProvider.overrideWith((ref, _) => null),
    serverMembersProvider.overrideWith((ref, _) async => const []),
    ownerNoticeProvider.overrideWith(() => _Notices(notices)),
  ]));
  addTearDown(container.dispose);
  await tester.pumpWidget(UncontrolledProviderScope(
    container: container,
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: phone
          ? const MobileServerSettingsRoute(serverId: _sid)
          : const Scaffold(body: AccessPage(serverId: _sid)),
    ),
  ));
  await tester.pumpAndSettle();
  if (phone) {
    await tester.tap(find.text('Access'));
    await tester.pumpAndSettle();
  }
  return container;
}

ServerSettingsDraftNotifier _draft(ProviderContainer c) =>
    c.read(serverSettingsDraftProvider(_sid).notifier);

Set<OwnerNotice> _left(ProviderContainer c) =>
    c.read(ownerNoticeProvider)[_sid] ?? const {};

void main() {
  setUpAll(() => RustLib.initMock(api: _api));
  setUp(() {
    _api
      ..paused = false
      ..resets = 0
      ..writes.clear();
  });

  group('Access notices', () {
    testWidgets('the owner hears that joins wait, beside the daily limit',
        (tester) async {
      await _pump(tester);
      expect(find.text(kJoinsWaitingTitle), findsOneWidget);
      expect(find.text(kJoinsWaitingText), findsOneWidget);
      expect(find.text('Raise limit'), findsOneWidget);
      expect(find.text(_paceRow), findsOneWidget);
      expect(find.text('Reset invite link'), findsOneWidget,
          reason: 'the notice names the reset, so the row stays');
    });

    testWidgets('nobody but the owner sees the notice or the limit',
        (tester) async {
      await _pump(tester, role: 'admin',
          notices: {OwnerNotice.joinsWaiting, OwnerNotice.checkpointTooLarge});
      expect(find.text(kJoinsWaitingTitle), findsNothing);
      expect(find.text(kCheckpointTooLargeTitle), findsNothing);
      expect(find.text(_paceRow), findsNothing);
    });

    testWidgets('paused invite links outrank joins waiting', (tester) async {
      _api.paused = true;
      await _pump(tester,
          notices: {OwnerNotice.joinsWaiting, OwnerNotice.checkpointTooLarge});
      expect(find.text('Invite links are paused'), findsOneWidget);
      expect(find.text(kJoinsWaitingTitle), findsNothing);
      expect(find.text(kCheckpointTooLargeTitle), findsNothing);
    });

    testWidgets('joins waiting outrank a checkpoint too large', (tester) async {
      await _pump(tester,
          notices: {OwnerNotice.joinsWaiting, OwnerNotice.checkpointTooLarge});
      expect(find.text(kJoinsWaitingTitle), findsOneWidget);
      expect(find.text(kCheckpointTooLargeTitle), findsNothing);
    });

    testWidgets('a checkpoint too large says what the owner can do',
        (tester) async {
      await _pump(tester, notices: {OwnerNotice.checkpointTooLarge});
      expect(find.text(kCheckpointTooLargeTitle), findsOneWidget);
      expect(find.text(kCheckpointTooLargeText), findsOneWidget);
      expect(find.text('Raise limit'), findsNothing);
    });

    testWidgets('no notice, no notice row', (tester) async {
      await _pump(tester, notices: const {});
      expect(find.text(kJoinsWaitingTitle), findsNothing);
      expect(find.text(kCheckpointTooLargeTitle), findsNothing);
      expect(find.text(_paceRow), findsOneWidget);
    });

    testWidgets('Raise limit puts the cursor in the daily limit',
        (tester) async {
      final c = await _pump(tester, storedPace: '120');
      final field = find.byWidgetPredicate((w) =>
          w is EditableText && w.controller == _draft(c).freshMemberPace);
      expect(tester.widget<EditableText>(field).focusNode.hasFocus, isFalse);
      await tester.tap(find.text('Raise limit'));
      await tester.pumpAndSettle();
      expect(tester.widget<EditableText>(field).focusNode.hasFocus, isTrue);
      expect(_draft(c).freshMemberPace.selection,
          const TextSelection(baseOffset: 0, extentOffset: 3),
          reason: 'typing replaces the old number');
    });

    testWidgets('a confirmed invite reset clears joins waiting',
        (tester) async {
      final c = await _pump(tester);
      await tester.tap(find.text('Reset link'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Reset link').last);
      await tester.pumpAndSettle();
      expect(_api.resets, 1);
      expect(_left(c), isEmpty);
      expect(find.text(kJoinsWaitingTitle), findsNothing);
      await tester.pump(const Duration(seconds: 10));
    });

    testWidgets('the phone shows the same notice', (tester) async {
      await _pump(tester, phone: true);
      expect(find.text(kJoinsWaitingTitle), findsOneWidget);
      expect(find.text(_paceRow), findsOneWidget);
    }, variant: TargetPlatformVariant.only(TargetPlatform.android));
  });

  group('New members per day', () {
    testWidgets('the stored value fills the field', (tester) async {
      final c = await _pump(tester, storedPace: '250');
      expect(_draft(c).freshMemberPace.text, '250');
    });

    testWidgets('raising it writes the setting and clears joins waiting',
        (tester) async {
      final c = await _pump(tester, storedPace: '');
      _draft(c).freshMemberPace.text = '800';
      await _draft(c).save();
      expect(_api.writes['fresh_member_pace'], '800');
      expect(_left(c), isEmpty);
      await tester.pumpAndSettle();
      expect(find.text(kJoinsWaitingTitle), findsNothing);
    });

    testWidgets('lowering it keeps joins waiting', (tester) async {
      final c = await _pump(tester, storedPace: '1000');
      _draft(c).freshMemberPace.text = '200';
      await _draft(c).save();
      expect(_api.writes['fresh_member_pace'], '200');
      expect(_left(c), {OwnerNotice.joinsWaiting});
    });

    testWidgets('blank asks for the default, never an empty value',
        (tester) async {
      final c = await _pump(tester, storedPace: '100');
      _draft(c).freshMemberPace.text = '';
      await _draft(c).save();
      expect(_api.writes['fresh_member_pace'], '$kFreshMemberPaceDefault');
      expect(_left(c), isEmpty, reason: '100 to 500 is more room');
    });

    testWidgets('an untouched field writes nothing', (tester) async {
      final c = await _pump(tester, storedPace: '');
      _draft(c).name.text = 'Renamed';
      await _draft(c).save();
      expect(_api.writes.containsKey('fresh_member_pace'), isFalse);
    });

    for (final bad in ['0', '5001', '9999']) {
      testWidgets('$bad is refused before anything is written',
          (tester) async {
        final c = await _pump(tester, storedPace: '');
        _draft(c).name.text = 'Renamed';
        _draft(c).freshMemberPace.text = bad;
        await expectLater(
            _draft(c).save(),
            throwsA(isA<ServerDraftError>().having((e) => e.message,
                'message', 'New members per day must be from 1 to 5000.')));
        expect(_api.writes, isEmpty);
        expect(_draft(c).freshMemberPace.text, bad,
            reason: 'the edit stays for the owner to fix');
      });
    }

    testWidgets('the ends of the range are allowed', (tester) async {
      final c = await _pump(tester, storedPace: '');
      _draft(c).freshMemberPace.text = '5000';
      await _draft(c).save();
      expect(_api.writes['fresh_member_pace'], '5000');
      _draft(c).freshMemberPace.text = '1';
      await _draft(c).save();
      expect(_api.writes['fresh_member_pace'], '1');
    });
  });
}
