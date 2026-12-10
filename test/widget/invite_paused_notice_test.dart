import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_copy_field.dart';
import 'package:hollow/src/ui/dialogs/invite_dialog.dart';
import 'package:hollow/src/ui/server_settings/pages/access_page.dart';
import 'package:hollow/src/ui/server_settings/server_settings_catalog.dart';

// HOL-SEC-235's notice (Vitalik, Nov 27): after the owner's recovery or a lost
// device's removal, invite links from before it let nobody in until a reset. The
// owner sees that on Access and in the invite dialog, with a one-tap reset, and
// the notice goes once the reset key stands. Rust decides (`invite_links_paused`).
// Anyone else who could hand the link out (tmp7 item 11) is told to ask the
// owner instead, with no button. One live read (`invite_link`) answers the
// pause and the key together, and no link shows until it says the links work.

const _title = 'Invite links are paused';
const _dialogText = 'Your invite links are paused. $kInvitePausedReason';
final _newKey = 'N' * 43;
final _otherKey = 'K' * 43;

/// What the stored state names: behind the live read after a slow commit.
final _staleKey = 'S' * 43;

class _Api implements RustLibApi {
  bool paused = true;
  bool unanswered = false;
  bool failReset = false;

  /// What a read answers instead of [paused] (`null` = Rust cannot tell).
  bool unknown = false;

  /// The read throws (no Rust answer at all).
  bool failRead = false;

  /// Whether the reset lifts the pause (it may not: another cut, another key).
  bool lifts = true;

  /// A reset held for this device's clock until then.
  int? heldUntil;
  int resets = 0;
  String key = _newKey;

  /// The server is ours (Rust: we are its anchored owner).
  bool ours = true;

  @override
  Future<crdt_api.InviteLinkFfi?> crateApiCrdtInviteLink(
          {required String serverId}) =>
      unanswered
          ? Completer<crdt_api.InviteLinkFfi?>().future
          : failRead
              ? Future.error(StateError('no node'))
              : Future.value(unknown
                  ? null
                  : crdt_api.InviteLinkFfi(
                      ours: ours, paused: paused, key: paused ? null : key));

  @override
  Future<crdt_api.InviteResetFfi> crateApiCrdtResetServerInviteLink(
      {required String serverId}) async {
    resets++;
    if (failReset) throw StateError('the send failed');
    if (lifts && heldUntil == null) paused = false;
    return crdt_api.InviteResetFfi(startsAtMs: heldUntil);
  }

  @override
  String? crateApiCrdtServerInviteKey({required String serverId}) => _staleKey;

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
late BuildContext _ctx;

ProviderContainer _container(String role) => ProviderContainer(overrides: [
      myRoleProvider.overrideWith((ref, _) async => role),
      serverSettingProvider.overrideWith((ref, _) async => ''),
      serverCapacityProvider.overrideWith((ref, _) => null),
    ]);

Future<ProviderContainer> _pump(WidgetTester tester, Widget body,
    {String role = 'owner'}) async {
  tester.view.physicalSize = const Size(1200, 2400);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final container = _container(role);
  addTearDown(container.dispose);
  await tester.pumpWidget(UncontrolledProviderScope(
    container: container,
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: Scaffold(body: Builder(builder: (context) {
        _ctx = context;
        return body;
      })),
    ),
  ));
  await tester.pumpAndSettle();
  return container;
}

/// Lets the toasts and the reset's settle timer run out.
Future<void> _drain(WidgetTester tester) =>
    tester.pump(kInvitePausedSettle + const Duration(seconds: 5));

/// What the event provider does on the reset's `ServerUpdated`.
Future<void> _serverUpdated(WidgetTester tester, ProviderContainer c) async {
  c.invalidate(inviteLinkProvider('srv1'));
  await tester.pumpAndSettle();
}

Future<void> _openInvite(WidgetTester tester) async {
  showInviteDialog(_ctx, 'srv1');
  await tester.pumpAndSettle();
}

void main() {
  setUpAll(() => RustLib.initMock(api: _api));
  setUp(() {
    _api
      ..paused = true
      ..unanswered = false
      ..failReset = false
      ..unknown = false
      ..failRead = false
      ..lifts = true
      ..heldUntil = null
      ..key = _newKey
      ..ours = true
      ..resets = 0;
  });

  group('Access', () {
    testWidgets('the owner sees paused links and resets them in one tap',
        (tester) async {
      final c = await _pump(tester, const AccessPage(serverId: 'srv1'));
      expect(find.text(_title), findsOneWidget);
      expect(find.text(kInvitePausedReason), findsOneWidget);
      expect(find.text('Reset invite link'), findsNothing,
          reason: 'the paused row stands in for the reset row, never beside it');
      await tester.tap(find.text('Reset link'));
      await tester.pump();
      expect(find.text('Reset the invite link?'), findsNothing,
          reason: 'paused links stop nothing that works: no confirm');
      expect(_api.resets, 1);
      await _serverUpdated(tester, c);
      expect(find.text(_title), findsNothing);
      expect(find.text('Reset invite link'), findsOneWidget);
      await _drain(tester);
    });

    testWidgets('a key set since the cut shows no notice', (tester) async {
      _api.paused = false;
      await _pump(tester, const AccessPage(serverId: 'srv1'));
      expect(find.text(_title), findsNothing);
      expect(find.text('Reset invite link'), findsOneWidget);
    });

    testWidgets('nothing shows before Rust answers', (tester) async {
      _api.unanswered = true;
      await _pump(tester, const AccessPage(serverId: 'srv1'));
      expect(find.text(_title), findsNothing);
      expect(find.text('Reset invite link'), findsOneWidget);
    });

    testWidgets('nobody but the owner sees it', (tester) async {
      await _pump(tester, const AccessPage(serverId: 'srv1'), role: 'admin');
      expect(find.text(_title), findsNothing);
      expect(find.text('Reset invite link'), findsNothing);
    });

    testWidgets('a read that cannot answer keeps the notice', (tester) async {
      final c = await _pump(tester, const AccessPage(serverId: 'srv1'));
      _api.unknown = true;
      await _serverUpdated(tester, c);
      expect(find.text(_title), findsOneWidget,
          reason: 'unknown is never read as lifted');
      _api
        ..unknown = false
        ..failRead = true;
      await _serverUpdated(tester, c);
      expect(find.text(_title), findsOneWidget,
          reason: 'a failed read is never read as lifted');
    });

    testWidgets('a confirmed reset Rust holds says when, not "reset"',
        (tester) async {
      _api
        ..paused = false
        ..heldUntil = DateTime.now().millisecondsSinceEpoch + 60000;
      await _pump(tester, const AccessPage(serverId: 'srv1'));
      await tester.tap(find.text('Reset link'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Reset link').last);
      await tester.pumpAndSettle();
      expect(_api.resets, 1);
      expect(find.text(kInvitePausedStartsSoon), findsOneWidget);
      expect(find.text('Invite link reset'), findsNothing);
      await _drain(tester);
    });

    testWidgets('a reset whose pause does not lift says so, never "reset"',
        (tester) async {
      _api.lifts = false;
      final c = await _pump(tester, const AccessPage(serverId: 'srv1'));
      await tester.tap(find.text('Reset link'));
      await tester.pump();
      await _serverUpdated(tester, c);
      expect(find.text('Invite link reset'), findsNothing,
          reason: 'queued is not lifted');
      await tester.pump(kInvitePausedSettle);
      expect(find.text(kInvitePausedStill), findsOneWidget);
      expect(find.text('Invite link reset'), findsNothing);
      expect(find.text(_title), findsOneWidget);
      await _drain(tester);
    });

    testWidgets('a reset held for the clock says when, then says reset',
        (tester) async {
      _api.heldUntil = DateTime.now().millisecondsSinceEpoch + 60000;
      final c = await _pump(tester, const AccessPage(serverId: 'srv1'));
      await tester.tap(find.text('Reset link'));
      await tester.pump();
      expect(find.text(kInvitePausedStartsSoon), findsOneWidget);
      expect(find.text('Invite link reset'), findsNothing);
      await tester.pump(const Duration(seconds: 40));
      expect(find.text(kInvitePausedStill), findsNothing,
          reason: 'a held reset waits for its time before giving up');
      _api.paused = false;
      await _serverUpdated(tester, c);
      expect(find.text('Invite link reset'), findsOneWidget);
      expect(find.text(_title), findsNothing);
      await _drain(tester);
    });

    testWidgets('a failed reset says so and keeps the notice', (tester) async {
      _api.failReset = true;
      await _pump(tester, const AccessPage(serverId: 'srv1'));
      await tester.tap(find.text('Reset link'));
      await tester.pumpAndSettle();
      expect(find.text(kInvitePausedResetFailed), findsOneWidget);
      expect(find.text(_title), findsOneWidget);
      await _drain(tester);
    });
  });

  group('Invite dialog', () {
    testWidgets('paused links offer the reset, then the new link',
        (tester) async {
      final c = await _pump(tester, const SizedBox.expand());
      await _openInvite(tester);
      expect(find.text(_dialogText), findsOneWidget);
      expect(find.byType(HollowCopyField), findsNothing,
          reason: 'a link that lets nobody in is not offered for copying');
      await tester.tap(find.text('Reset invite link'));
      await tester.pump();
      expect(_api.resets, 1);
      await _serverUpdated(tester, c);
      expect(find.text(_dialogText), findsNothing);
      expect(find.text('Reset invite link'), findsNothing);
      final field = tester.widget<HollowCopyField>(find.byType(HollowCopyField));
      expect(field.value, contains('key=$_newKey'),
          reason: 'the dialog shows the reset key, never the paused one');
      expect(find.text('Invite link reset'), findsOneWidget);
      await _drain(tester);
    });

    testWidgets('a key set since the cut shows the link as it is',
        (tester) async {
      _api.paused = false;
      await _pump(tester, const SizedBox.expand());
      await _openInvite(tester);
      expect(find.text(_dialogText), findsNothing);
      expect(find.text('Reset invite link'), findsNothing);
      expect(tester.widget<HollowCopyField>(find.byType(HollowCopyField)).value,
          contains('key=$_newKey'));
    });

    testWidgets('nothing shows before Rust answers, not even the link',
        (tester) async {
      _api.unanswered = true;
      await _pump(tester, const SizedBox.expand());
      await _openInvite(tester);
      expect(find.text(_dialogText), findsNothing);
      expect(find.byType(HollowCopyField), findsNothing,
          reason: 'a link nobody judged may let nobody in');
      expect(find.textContaining('Anyone with this link'), findsNothing);
    });

    testWidgets('a first read that cannot answer says so, with no link',
        (tester) async {
      _api.unknown = true;
      await _pump(tester, const SizedBox.expand());
      await _openInvite(tester);
      expect(find.byType(HollowCopyField), findsNothing);
      expect(find.text(_dialogText), findsNothing);
      expect(find.text(kInviteLinkUnknown), findsOneWidget);
    });

    testWidgets('the link carries the key the read judged, never the stored one',
        (tester) async {
      _api.paused = false;
      await _pump(tester, const SizedBox.expand());
      await _openInvite(tester);
      final value =
          tester.widget<HollowCopyField>(find.byType(HollowCopyField)).value;
      expect(value, contains('key=$_newKey'));
      expect(value, isNot(contains(_staleKey)),
          reason: 'the stored state can lag the live read after a slow commit');
    });

    testWidgets(
        'R1 a read that answers false with no reset toasts a reset and offers '
        'the paused link', (tester) async {
      final c = await _pump(tester, const SizedBox.expand());
      await _openInvite(tester);
      expect(find.text(_dialogText), findsOneWidget);
      _api.unknown = true;
      await _serverUpdated(tester, c);
      expect(find.text(_dialogText), findsOneWidget,
          reason: 'a read that cannot answer keeps the notice');
      expect(find.byType(HollowCopyField), findsNothing);
      _api
        ..unknown = false
        ..paused = false;
      await _serverUpdated(tester, c);
      expect(_api.resets, 0);
      expect(find.text('Invite link reset'), findsNothing,
          reason: 'only a reset sent here is toasted');
      await _drain(tester);
    });

    testWidgets('R2 a reset whose pause does not lift says so inside',
        (tester) async {
      _api.lifts = false;
      final c = await _pump(tester, const SizedBox.expand());
      await _openInvite(tester);
      await tester.tap(find.text('Reset invite link'));
      await tester.pump();
      await _serverUpdated(tester, c);
      expect(find.text('Invite link reset'), findsNothing);
      await tester.pump(kInvitePausedSettle);
      await tester.pump();
      expect(find.text(kInvitePausedStill), findsOneWidget);
      expect(find.text('Invite link reset'), findsNothing);
      expect(find.byType(HollowCopyField), findsNothing);
      await _drain(tester);
    });

    testWidgets('a reset held for the clock says when the link starts',
        (tester) async {
      _api.heldUntil = DateTime.now().millisecondsSinceEpoch + 60000;
      final c = await _pump(tester, const SizedBox.expand());
      await _openInvite(tester);
      await tester.tap(find.text('Reset invite link'));
      await tester.pump();
      expect(find.text(kInvitePausedStartsSoon), findsOneWidget);
      expect(find.byType(HollowCopyField), findsNothing);
      _api.paused = false;
      await _serverUpdated(tester, c);
      expect(find.text('Invite link reset'), findsOneWidget);
      expect(tester.widget<HollowCopyField>(find.byType(HollowCopyField)).value,
          contains('key=$_newKey'));
      await _drain(tester);
    });

    testWidgets('a held reset never keeps the dialog from closing',
        (tester) async {
      _api.heldUntil = DateTime.now().millisecondsSinceEpoch + 60000;
      await _pump(tester, const SizedBox.expand());
      await _openInvite(tester);
      await tester.tap(find.text('Reset invite link'));
      await tester.pump();
      expect(find.text(kInvitePausedStartsSoon), findsOneWidget);
      await tester.tap(find.bySemanticsLabel('Close'));
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      expect(find.text('Invite link'), findsNothing,
          reason: 'closed at once, long before the held time');
      await _drain(tester);
    });

    testWidgets("another device's reset shows its link at once",
        (tester) async {
      _api.paused = false;
      final c = await _pump(tester, const SizedBox.expand());
      await _openInvite(tester);
      _api.key = _otherKey;
      await _serverUpdated(tester, c);
      expect(tester.widget<HollowCopyField>(find.byType(HollowCopyField)).value,
          contains('key=$_otherKey'),
          reason: 'the link follows the key in force, never a copy taken once');
    });

    testWidgets('a failed reset is said inside the dialog', (tester) async {
      _api.failReset = true;
      await _pump(tester, const SizedBox.expand());
      await _openInvite(tester);
      await tester.tap(find.text('Reset invite link'));
      await tester.pumpAndSettle();
      expect(find.text(kInvitePausedResetFailed), findsOneWidget);
      expect(find.text(_dialogText), findsOneWidget);
      await _drain(tester);
    });
  });

  // An admin (or any member) the owner's notice never reaches: the links are
  // paused on its replica too, so it is told to ask the owner, with no button.
  group('Everyone else', () {
    setUp(() => _api
      ..ours = false
      ..paused = true);

    testWidgets('an admin on Access is told to ask the owner, with no button',
        (tester) async {
      await _pump(tester, const AccessPage(serverId: 'srv1'), role: 'admin');
      expect(find.text(_title), findsOneWidget);
      expect(find.text(kInvitePausedAskOwnerShort), findsOneWidget);
      expect(find.text(kInvitePausedReason), findsNothing);
      expect(find.text('Reset link'), findsNothing,
          reason: 'only the owner can reset the link');
      expect(find.text('Reset invite link'), findsNothing);
    });

    testWidgets('an admin in the invite dialog gets the line, not a dead link',
        (tester) async {
      await _pump(tester, const SizedBox.expand(), role: 'admin');
      await _openInvite(tester);
      expect(find.text(kInvitePausedAskOwner), findsOneWidget);
      expect(find.byType(HollowCopyField), findsNothing,
          reason: 'a link that lets nobody in is not offered for copying');
      expect(find.text('Reset invite link'), findsNothing);
      expect(find.byType(HollowButton), findsNothing,
          reason: 'nothing here can lift the pause');
    });

    testWidgets("the line goes once the owner's reset reaches us",
        (tester) async {
      final c = await _pump(tester, const SizedBox.expand(), role: 'admin');
      await _openInvite(tester);
      expect(find.text(kInvitePausedAskOwner), findsOneWidget);
      _api.paused = false;
      await _serverUpdated(tester, c);
      expect(find.text(kInvitePausedAskOwner), findsNothing);
      expect(tester.widget<HollowCopyField>(find.byType(HollowCopyField)).value,
          contains('key=$_newKey'));
    });

    testWidgets('a read that cannot answer keeps the line', (tester) async {
      final c = await _pump(tester, const AccessPage(serverId: 'srv1'),
          role: 'admin');
      _api.unknown = true;
      await _serverUpdated(tester, c);
      expect(find.text(kInvitePausedAskOwnerShort), findsOneWidget,
          reason: 'unknown is not "not paused"');
    });

    testWidgets('links that are not paused show as they are', (tester) async {
      _api.paused = false;
      await _pump(tester, const SizedBox.expand(), role: 'member');
      await _openInvite(tester);
      expect(find.text(kInvitePausedAskOwner), findsNothing);
      expect(find.byType(HollowCopyField), findsOneWidget);
    });

    testWidgets('the owner keeps its own notice and reset, never the line',
        (tester) async {
      _api.ours = true;
      await _pump(tester, const AccessPage(serverId: 'srv1'));
      expect(find.text(kInvitePausedReason), findsOneWidget);
      expect(find.text('Reset link'), findsOneWidget);
      expect(find.text(kInvitePausedAskOwnerShort), findsNothing);
      await _openInvite(tester);
      expect(find.text(_dialogText), findsOneWidget);
      expect(find.text('Reset invite link'), findsOneWidget);
      expect(find.text(kInvitePausedAskOwner), findsNothing);
    });

    testWidgets('the owner never gets the line, whatever the member read says',
        (tester) async {
      await _pump(tester, const AccessPage(serverId: 'srv1'));
      expect(find.text(kInvitePausedAskOwnerShort), findsNothing);
      expect(find.text('Reset invite link'), findsOneWidget);
    });

    test('a plain member, with no right to manage the server, has no Access '
        'page to see it on', () {
      expect(
          serverSettingsPagesFor(
              Permission.sendMessages | Permission.readMessages),
          isNot(contains(ServerSettingsPage.access)));
    });
  });

  // Hostile review (F1): unknown must not read as "not paused".
  group('Review: unknown member read', () {
    setUp(() => _api
      ..ours = false
      ..paused = false
      ..unknown = true);

    testWidgets(
        'a first member read that cannot answer does not hand out the link',
        (tester) async {
      await _pump(tester, const SizedBox.expand(), role: 'admin');
      await _openInvite(tester);
      expect(find.byType(HollowCopyField), findsNothing,
          reason: 'unknown reads as not paused: the dead link is offered');
      expect(find.text(kInvitePausedAskOwner), findsNothing);
    });

    testWidgets('a member read still loading hands out nothing either',
        (tester) async {
      _api
        ..unknown = false
        ..unanswered = true;
      await _pump(tester, const SizedBox.expand(), role: 'member');
      await _openInvite(tester);
      expect(find.byType(HollowCopyField), findsNothing);
      expect(find.text(kInvitePausedAskOwner), findsNothing);
    });
  });
}
