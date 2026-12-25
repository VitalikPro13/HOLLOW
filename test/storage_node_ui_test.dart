import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/call_record.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_place.dart';
import 'package:hollow/src/ui/storage_node/node_link_status.dart';
import 'package:hollow/src/ui/storage_node/node_offer_card.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';
import 'package:hollow/src/ui/storage_node/storage_node_privacy.dart';
import 'package:hollow/src/ui/storage_node/storage_node_settings.dart';

import 'helpers/test_app.dart';

/// What the storage node actions were asked, in order.
class _Calls extends NodeActions {
  _Calls({this.probed = _fresh}) : super(onChanged: _none);
  final NodeProbeView probed;
  final calls = <String>[];

  static void _none() {}

  @override
  Future<NodeProbeView> probe(String endpoint) async {
    calls.add('probe $endpoint');
    return probed;
  }

  @override
  Future<void> connect(String endpoint, String nodeId, String token) async =>
      calls.add('connect $endpoint $nodeId "$token"');

  /// While set, an answer waits for it: the busy state shows meanwhile.
  Completer<void>? hold;

  @override
  Future<void> answerOffer(String owner, bool accept) async {
    calls.add('answer $owner $accept');
    await hold?.future;
  }

  @override
  Future<void> setGrants(String mode,
          {required List<String> picks, required List<String> leftOut}) async =>
      calls.add('grants $mode picks=$picks leftOut=$leftOut');

  @override
  Future<void> dismissForeignOffer(String friend) async =>
      calls.add('dismiss $friend');
}

const _fresh = NodeProbeView(
  endpoint: 'https://node.example.org/',
  nodeId: 'c41d09e7aa3b5f2816e0d7c94b3a1f65',
  fingerprint: 'c41d-09e7-aa3b-5f28-16e0-d7c9-4b3a-1f65',
);

const _trusted = OwnNodeView(
  endpoint: 'https://node.example.org/',
  nodeId: '7f3ac1e09b2d48f6a5c3e71d0b9f42a8',
  fingerprint: '7f3a-c1e0-9b2d-48f6-a5c3-e71d-0b9f-42a8',
  health: OwnNodeHealth.keyChanged,
);

node_api.OwnNodeHealthFfi _health({
  bool answers = true,
  bool accepting = true,
  bool? holds,
  bool keyChanged = false,
  int atMs = 1000,
}) =>
    node_api.OwnNodeHealthFfi(
      answers: answers,
      accepting: accepting,
      holds: holds,
      reachable: answers,
      keyChanged: keyChanged,
      homeNetwork: false,
      atMs: atMs,
      queued: 0,
      uploading: 0,
      waiting: 0,
      failed: 0,
    );

Widget _host(Widget child, List<Override> overrides) => ProviderScope(
      overrides: hollowTestOverrides(extra: overrides),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(body: child),
      ),
    );

/// Storage nodes S8: what the node screens say, how Rust's answers map onto
/// them, and that a node key is trusted only by the person's compare.
void main() {
  const healthy = NodeLinkView(
    weOffer: true,
    theyAccepted: true,
    theyOffer: true,
    weAccepted: true,
    theirOwnerOk: true,
    theirFriendOk: true,
    ourNodeOk: true,
    weReachTheirs: true,
  );

  group('fingerprint layout', () {
    test('a fingerprint shows as two lines of four groups, never broken inside a group', () {
      expect(nodeFingerprintLines('4e73-44f8-3931-028c-183c-1c78-062f-8cb4'),
          '4e73-44f8-3931-028c\n183c-1c78-062f-8cb4');
    });
    test('any other shape is shown as Rust spelled it', () {
      expect(nodeFingerprintLines('ab-cd'), 'ab-cd');
    });
  });

  group('node link status', () {
    test('healthy both ways reads working for both', () {
      expect(nodeOwnerLine(healthy, 'Maya').tone, NodeTone.good);
      expect(nodeFriendLine(healthy, 'Maya').tone, NodeTone.good);
      expect(nodeLinkHasProblem(healthy), isFalse);
    });

    test('the friend cannot reach our node: a problem, named', () {
      const v = NodeLinkView(
          weOffer: true, theyAccepted: true, ourNodeOk: true, theirFriendOk: false);
      final line = nodeOwnerLine(v, 'Maya');
      expect(line.tone, NodeTone.problem);
      expect(line.text, contains('Maya'));
      expect(nodeLinkHasProblem(v), isTrue);
    });

    test('our own node down outranks what the friend says', () {
      const v = NodeLinkView(
          weOffer: true, theyAccepted: true, ourNodeOk: false, theirFriendOk: true);
      expect(nodeOwnerLine(v, 'Maya').text, "Your box isn't answering.");
    });

    test('no answer yet and not now are neutral, never a problem', () {
      const v = NodeLinkView(weOffer: true, theyOffer: true, weAccepted: false);
      expect(nodeOwnerLine(v, 'Maya').tone, NodeTone.neutral);
      expect(nodeFriendLine(v, 'Maya').tone, NodeTone.neutral);
      expect(nodeLinkHasProblem(v), isFalse);
    });

    test('unknown health claims nothing', () {
      const v = NodeLinkView(theyOffer: true, weAccepted: true);
      expect(nodeFriendLine(v, 'Maya').tone, NodeTone.neutral);
    });

    test('a direction nobody offered draws nothing', () {
      expect(const NodeLinkView().isEmpty, isTrue);
      expect(const NodeLinkView(theyOffer: true).isEmpty, isFalse);
    });
  });

  group("our node's health, from what Rust saw", () {
    test('a changed key outranks everything', () {
      expect(ownNodeHealthFrom(_health(keyChanged: true)),
          OwnNodeHealth.keyChanged);
      expect(ownNodeHealthFrom(_health(keyChanged: true, atMs: 0)),
          OwnNodeHealth.keyChanged);
    });

    test('nothing seen yet is checking, never a verdict', () {
      expect(ownNodeHealthFrom(null), OwnNodeHealth.checking);
      expect(ownNodeHealthFrom(_health(answers: false, atMs: 0)),
          OwnNodeHealth.checking);
    });

    test('silence, then missing files, then no room', () {
      expect(ownNodeHealthFrom(_health(answers: false, holds: false)),
          OwnNodeHealth.notAnswering);
      expect(ownNodeHealthFrom(_health(holds: false, accepting: false)),
          OwnNodeHealth.missing);
      expect(ownNodeHealthFrom(_health(accepting: false)), OwnNodeHealth.full);
      expect(ownNodeHealthFrom(_health(holds: true)), OwnNodeHealth.ok);
    });

    test('the view carries the fingerprint Rust spelled and the figures', () {
      final v = ownNodeViewFrom(
        const node_api.OwnNodeFfi(
            endpoint: 'https://n.example/', nodeId: 'ab', fingerprint: 'ab-cd'),
        node_api.OwnNodeHealthFfi(
          answers: true,
          accepting: true,
          reachable: true,
          keyChanged: false,
          homeNetwork: false,
          atMs: 5000,
          queued: 0,
          uploading: 0,
          waiting: 0,
          failed: 0,
          usedBytes: BigInt.from(10),
          quotaBytes: BigInt.from(100),
          maxFileBytes: BigInt.from(50),
        ),
        const ['maya'],
      );
      expect(v.fingerprint, 'ab-cd');
      expect((v.usedBytes, v.quotaBytes, v.maxFileBytes), (10, 100, 50));
      expect(v.checkedAt, DateTime.fromMillisecondsSinceEpoch(5000));
      expect(v.friendsUsing, ['maya']);
    });
  });

  test('an offer note is placed by its time among the calls', () {
    final t0 = DateTime(2026, 12, 1, 10);
    final offer = NodeOfferView(
        owner: 'maya', host: 'n.example', at: t0.add(const Duration(hours: 2)));
    final marks = <DmTimelineMark>[offer];
    final before = callRecordsAround(
        records: marks,
        previous: t0,
        current: t0.add(const Duration(hours: 3)),
        isNewest: false,
        historyComplete: true);
    expect(before.before, [offer]);
    final after = callRecordsAround(
        records: marks,
        previous: null,
        current: t0,
        isNewest: true,
        historyComplete: true);
    expect(after.after, [offer], reason: 'newer than the newest row: below it');
  });

  test('every node string: no em dash, no colon standing in for one', () {
    const now = 0;
    final at = DateTime.fromMillisecondsSinceEpoch(now);
    final strings = <String>[
      kNodePageTitle, kNodeIntro, kNodeNotConnected, kNodeAddressLabel,
      kNodeTokenLabel, kNodeTokenHint, kNodeSetupNote, kNodeConnect,
      kNodeConnectTitle, kNodeChangeTitle, kNodeNext, kNodeTryAgain,
      kNodeAddressNote, kNodeTrustTokenNote, kNodeFingerprintTrusted,
      kNodeFingerprintNew, kNodeKeyReading, kNodeOfferAccepted,
      kNodeOfferDeclined, kNodeLinkProblemLabel, kNodePickFilter,
      kNodePhoneNone, kNodePhoneManage, kNodeRemoveTitle, kNodeRemoveSubtitle,
      kNodeSetupLine, kNodeSetupInfo, kNodeLimitsNote, kNodeHomeWarning,
      kNodeHomeInfo, kNodeWhoInfo, kNodeOffersInfo, kNodeTrustTitle, kNodeTrustBody, kNodeTrustConfirm,
      kNodeKeyChangedTitle, kNodeKeyChangedBody, kNodeKeyChangedConfirm,
      kNodeWhoTitle, kNodeWhoNoNode, kNodePickTitle, kNodePickBody,
      kNodeOffersTitle, kNodeOfferNotificationBody,
      kNodeOpenSettings, kNodeOpenSettingsLabel, nodeOfferActionLabel('Maya'),
      for (final (_, l) in kNodeWhoOptions) l,
      for (final (_, l) in kNodeOffersOptions) l,
      for (final m in ['none', 'all', 'picked']) nodeWhoSubtitle(m),
      for (final v in ['ask', 'always', 'never']) nodeOffersSubtitle(v),
      nodeOfferTitle('Maya'), nodeOfferBody('Maya'),
      nodeForeignOfferText('Maya'),
      for (final h in OwnNodeHealth.values)
        nodeStatusText(
            OwnNodeView(
                endpoint: 'https://n.example',
                nodeId: 'ab',
                fingerprint: 'ab',
                health: h,
                checkedAt: at),
            at.add(const Duration(minutes: 5))),
      nodeOwnerLine(healthy, 'Maya').text,
      nodeFriendLine(healthy, 'Maya').text,
    ];
    for (final s in strings) {
      expect(s.contains('—'), isFalse, reason: s);
      expect(s.contains('–'), isFalse, reason: s);
      expect(RegExp(r':\s').hasMatch(s), isFalse, reason: s);
    }
  });

  // The settings pattern of Dec 19: one short line, privacy costs in it.
  test('every storage node setting line is short and carries its privacy cost',
      () {
    for (final s in [
      kNodeSetupLine, kNodeReadFailedNote, kNodeRemoveSubtitle, kNodeWhoNoNode,
      kNodeHomeWarning,
      for (final m in ['none', 'all', 'picked']) nodeWhoSubtitle(m),
      nodeWhoSubtitle('all', leftOut: 2),
      for (final v in ['ask', 'always', 'never']) nodeOffersSubtitle(v),
    ]) {
      expect(s.length, lessThanOrEqualTo(120), reason: s);
    }
    expect(nodeOffersSubtitle('always'), contains('sees your IP address'));
    for (final shared in [
      nodeWhoSubtitle('all'),
      nodeWhoSubtitle('all', leftOut: 1),
      nodeWhoSubtitle('picked'),
    ]) {
      expect(shared, contains("shows them your box's address"));
    }
    expect(nodeWhoSubtitle('none'), isNot(contains('address')));
  });

  test('words behind a storage node "i" still find their row', () {
    const cases = {
      'ip address': 'Storage box offers from friends',
      'big files': 'Who may use my storage box',
      'home network': 'Test connection',
      'photos videos': 'Server media limit',
    };
    for (final MapEntry(key: q, value: label) in cases.entries) {
      expect(settingsSearchHits(q, AgeGateMode.desktop).map((h) => h.label),
          contains(label), reason: q);
    }
  });

  test('Settings search finds the storage node rows', () {
    final hits = settingsSearchHits('blobd', AgeGateMode.desktop);
    expect(hits.map((h) => h.category), contains(SettingsCategory.storageNode));
    expect(
        settingsSearchHits('storage box', AgeGateMode.desktop)
            .map((h) => h.category),
        containsAll([SettingsCategory.storageNode, SettingsCategory.security]));
    // The page says box; people who host other apps still type node.
    for (final q in ['node', 'storage node', 'Storage Node']) {
      expect(
          settingsSearchHits(q, AgeGateMode.desktop).map((h) => h.category),
          containsAll([SettingsCategory.storageNode, SettingsCategory.security]),
          reason: q);
    }
  });

  group('first trust of a node key (Q12), the Dart half', () {
    testWidgets('connect names only the node id whose fingerprint was shown',
        (tester) async {
      final actions = _Calls(probed: const NodeProbeView(
        endpoint: 'https://node.example.org/',
        nodeId: 'c41d09e7aa3b5f2816e0d7c94b3a1f65',
        fingerprint: 'c41d-09e7-aa3b-5f28-16e0-d7c9-4b3a-1f65',
        claimed: true,
      ));
      await tester.pumpWidget(_host(const NodeConnectDialog(),
          [nodeActionsProvider.overrideWithValue(actions)]));
      await tester.enterText(
          find.byKey(const ValueKey('node-address')), 'node.example.org');
      await tester.pump();
      await tester.tap(find.text(kNodeNext));
      await tester.pumpAndSettle();
      expect(actions.calls, ['probe node.example.org']);
      expect(find.text(kNodeTrustTitle), findsOneWidget);
      expect(find.text(nodeFingerprintLines('c41d-09e7-aa3b-5f28-16e0-d7c9-4b3a-1f65')),
          findsOneWidget);
      expect(find.byKey(const ValueKey('node-token')), findsNothing,
          reason: 'a claimed node asks no token');
      await tester.tap(find.text(kNodeTrustConfirm));
      await tester.pumpAndSettle();
      expect(actions.calls.last,
          'connect https://node.example.org/ c41d09e7aa3b5f2816e0d7c94b3a1f65 ""');
    });

    testWidgets('an unclaimed node waits for its token; Cancel trusts nothing',
        (tester) async {
      final actions = _Calls();
      await tester.pumpWidget(_host(const NodeConnectDialog(),
          [nodeActionsProvider.overrideWithValue(actions)]));
      await tester.enterText(
          find.byKey(const ValueKey('node-address')), 'node.example.org');
      await tester.pump();
      await tester.tap(find.text(kNodeNext));
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey('node-token')), findsOneWidget);
      final tokenField = tester.widget<TextField>(find.descendant(
          of: find.byKey(const ValueKey('node-token')),
          matching: find.byType(TextField)));
      expect(tokenField.autocorrect, isFalse,
          reason: 'the keyboard never changes the token');
      expect(tokenField.enableSuggestions, isFalse,
          reason: 'nor learns it');
      final confirm = find.widgetWithText(HollowButton, kNodeTrustConfirm);
      expect(tester.widget<HollowButton>(confirm).onPressed, isNull,
          reason: 'no token, no confirm');
      await tester.enterText(find.byKey(const ValueKey('node-token')), 'ab' * 32);
      await tester.pump();
      expect(tester.widget<HollowButton>(confirm).onPressed, isNotNull);
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      expect(actions.calls.where((c) => c.startsWith('connect')), isEmpty);
    });

    testWidgets('a changed key shows both fingerprints and trusts the new one '
        'only on the explicit confirm', (tester) async {
      final actions = _Calls();
      await tester.pumpWidget(_host(
          const NodeConnectDialog(replacing: _trusted, keyChanged: true),
          [nodeActionsProvider.overrideWithValue(actions)]));
      await tester.pumpAndSettle();
      expect(actions.calls, ['probe https://node.example.org/'],
          reason: 'it reads the new key at once');
      expect(find.text(kNodeKeyChangedTitle), findsOneWidget);
      expect(find.text(nodeFingerprintLines(_trusted.fingerprint)), findsOneWidget);
      expect(find.text(nodeFingerprintLines(_fresh.fingerprint)), findsOneWidget);
      expect(actions.calls.where((c) => c.startsWith('connect')), isEmpty,
          reason: 'never trusted by itself');
      await tester.enterText(find.byKey(const ValueKey('node-token')), 'ab' * 32);
      await tester.pump();
      await tester.tap(find.text(kNodeKeyChangedConfirm));
      await tester.pumpAndSettle();
      expect(actions.calls.last,
          'connect https://node.example.org/ ${_fresh.nodeId} "${'ab' * 32}"');
    });
  });

  group('the offer in the DM', () {
    final at = DateTime(2026, 12, 1, 10);

    testWidgets('an unanswered offer asks; Not now sends a decline',
        (tester) async {
      final actions = _Calls();
      await tester.pumpWidget(_host(
          NodeOfferNote(
              note: NodeOfferView(owner: 'maya', host: 'n.example', at: at)),
          [nodeActionsProvider.overrideWithValue(actions)]));
      expect(find.text('Hollow'), findsOneWidget);
      expect(find.text('n.example'), findsOneWidget);
      await tester.tap(find.text(kNodeOfferNotNow));
      await tester.pumpAndSettle();
      expect(actions.calls, ['answer maya false']);
    });

    testWidgets('an answered offer says so, with nothing to press',
        (tester) async {
      await tester.pumpWidget(_host(
          NodeOfferNote(
              note: NodeOfferView(
                  owner: 'maya', host: 'n.example', state: 'accepted', at: at)),
          const []));
      expect(find.text(kNodeOfferAccepted), findsOneWidget);
      expect(find.byType(HollowButton), findsNothing);
    });

    testWidgets('the foreign offer alert dismisses on this device',
        (tester) async {
      final actions = _Calls();
      await tester.pumpWidget(_host(const NodeForeignOfferNotice(peerId: 'maya'), [
        nodeActionsProvider.overrideWithValue(actions),
        nodeForeignOfferProvider.overrideWith((_, m) => m == 'maya'),
      ]));
      await tester.tap(find.text(kNodeForeignDismiss));
      await tester.pump();
      expect(actions.calls, ['dismiss maya']);
    });
  });

  testWidgets('the warning dot shows only while the link has a problem',
      (tester) async {
    Future<void> pump(NodeLinkView v) => tester.pumpWidget(_host(
        const NodeLinkWarningDot(
            peerId: 'maya', child: SizedBox(width: 32, height: 32)),
        [nodeLinkViewProvider.overrideWith((_, _) => v)]));
    await pump(healthy);
    expect(find.byKey(const ValueKey('node-link-warning-dot')), findsNothing);
    await tester.pumpWidget(const SizedBox());
    await pump(const NodeLinkView(
        weOffer: true, theyAccepted: true, ourNodeOk: true, theirFriendOk: false));
    expect(find.byKey(const ValueKey('node-link-warning-dot')), findsOneWidget);
  });

  testWidgets('no link and no alert: those surfaces draw nothing',
      (tester) async {
    await tester.pumpWidget(_host(
        const Column(children: [
          NodeForeignOfferNotice(peerId: 'maya'),
          NodeLinkWarningDot(peerId: 'maya', child: SizedBox()),
          NodeLinkSummary(peerId: 'maya'),
        ]),
        [
          nodeLinkViewProvider.overrideWith((_, _) => null),
          nodeForeignOfferProvider.overrideWith((_, _) => false),
        ]));
    expect(find.byType(Text), findsNothing);
    expect(find.byKey(const ValueKey('node-link-warning-dot')), findsNothing);
  });

  group('S8 review fixes', () {
    testWidgets('Stop offering under All friends leaves out only that friend',
        (tester) async {
      final actions = _Calls();
      await tester.pumpWidget(_host(const NodeLinkSummary(peerId: 'maya'), [
        nodeActionsProvider.overrideWithValue(actions),
        nodeLinkViewProvider.overrideWith(
            (_, _) => const NodeLinkView(weOffer: true, theyAccepted: true)),
        nodeSharingProvider.overrideWithValue(
            const NodeSharingView(mode: 'all', leftOut: ['jonas'])),
      ]));
      await tester.tap(find.text(kNodeStopOffering));
      await tester.pumpAndSettle();
      expect(actions.calls, ['grants all picks=[] leftOut=[jonas, maya]'],
          reason: 'All friends stays, later friends still get an offer');
    });

    testWidgets('Stop offering under Picked friends drops that pick',
        (tester) async {
      final actions = _Calls();
      await tester.pumpWidget(_host(const NodeLinkSummary(peerId: 'maya'), [
        nodeActionsProvider.overrideWithValue(actions),
        nodeLinkViewProvider.overrideWith(
            (_, _) => const NodeLinkView(weOffer: true, theyAccepted: true)),
        nodeSharingProvider.overrideWithValue(
            const NodeSharingView(mode: 'picked', picks: ['jonas', 'maya'])),
      ]));
      await tester.tap(find.text(kNodeStopOffering));
      await tester.pumpAndSettle();
      expect(actions.calls, ['grants picked picks=[jonas] leftOut=[]']);
    });

    testWidgets('Privacy shows who All friends leaves out', (tester) async {
      await tester.pumpWidget(_host(
          const SingleChildScrollView(child: StorageNodePrivacyRows()), [
        ownNodeViewProvider.overrideWithValue(_trusted),
        nodeSharingProvider.overrideWithValue(
            const NodeSharingView(mode: 'all', leftOut: ['jonas'])),
      ]));
      expect(find.text(kNodeLeftOutTitle), findsOneWidget);
      expect(find.text(nodeWhoSubtitle('all', leftOut: 1)), findsOneWidget);
    });

    testWidgets('the pick dialog under All friends turns friends off',
        (tester) async {
      final actions = _Calls();
      await tester.pumpWidget(_host(
          Builder(
              builder: (c) => TextButton(
                  onPressed: () => showNodePickDialog(c),
                  child: const Text('open'))),
          [
            nodeActionsProvider.overrideWithValue(actions),
            nodeSharingProvider
                .overrideWithValue(const NodeSharingView(mode: 'all')),
          ]));
      await tester.tap(find.text('open'));
      await tester.pumpAndSettle();
      expect(find.text(kNodeLeftOutBody), findsOneWidget);
      await tester.tap(find.text(kNodePickSave));
      await tester.pumpAndSettle();
      expect(actions.calls, ['grants all picks=[] leftOut=[]']);
    });

    testWidgets('the pick dialog says when there is nobody to pick',
        (tester) async {
      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(extra: [
          nodeSharingProvider
              .overrideWithValue(const NodeSharingView(mode: 'picked')),
        ]),
        child: ProviderScope(
          overrides: [friendsProvider.overrideWith(_NoFriends.new)],
          child: MaterialApp(
            theme: HollowThemeData.dark(),
            home: Scaffold(
              body: Builder(
                  builder: (c) => TextButton(
                      onPressed: () => showNodePickDialog(c),
                      child: const Text('open'))),
            ),
          ),
        ),
      ));
      await tester.tap(find.text('open'));
      await tester.pumpAndSettle();
      expect(find.text(kNodePickNoFriends), findsOneWidget);
    });

    testWidgets('an unanswered offer is answerable from the profile, with a '
        'busy state and no double send', (tester) async {
      final actions = _Calls()..hold = Completer<void>();
      await tester.pumpWidget(_host(const NodeLinkSummary(peerId: 'maya'), [
        nodeActionsProvider.overrideWithValue(actions),
        nodeLinkViewProvider
            .overrideWith((_, _) => const NodeLinkView(theyOffer: true)),
      ]));
      expect(find.text(kNodeOfferNotNow), findsOneWidget);
      await tester.tap(find.text(kNodeUseIt));
      await tester.pump();
      final useIt = find.widgetWithText(HollowButton, kNodeUseIt);
      expect(tester.widget<HollowButton>(useIt).loading, isTrue);
      expect(
          tester
              .widget<HollowButton>(
                  find.widgetWithText(HollowButton, kNodeOfferNotNow))
              .onPressed,
          isNull,
          reason: 'one answer at a time');
      await tester.tap(find.text(kNodeUseIt), warnIfMissed: false);
      await tester.pump();
      expect(actions.calls, ['answer maya true'], reason: 'sent once');
      actions.hold!.complete();
      await tester.pumpAndSettle();
      expect(tester.widget<HollowButton>(useIt).loading, isFalse);
    });

    testWidgets('a failed read is not "No box connected"', (tester) async {
      await tester.pumpWidget(_host(
          const SingleChildScrollView(child: StorageNodeSettingsPage()), [
        ownNodeViewProvider.overrideWithValue(null),
        ownNodeReadFailedProvider.overrideWithValue(true),
      ]));
      expect(find.text(kNodeReadFailedTitle), findsOneWidget);
      expect(find.text(kNodeTryAgain), findsOneWidget);
      expect(find.text(kNodeNotConnected), findsNothing);
      expect(find.text(kNodeConnect), findsNothing);
    });

    testWidgets('the key-changed dialog says when the key could not be read',
        (tester) async {
      await tester.pumpWidget(_host(
          const NodeConnectDialog(replacing: _trusted, keyChanged: true),
          [nodeActionsProvider.overrideWithValue(_Failing())]));
      await tester.pumpAndSettle();
      expect(find.text(kNodeKeyReadFailed), findsOneWidget);
      expect(find.text(kNodeKeyReading), findsNothing);
    });

    testWidgets('the offer note reads as two sentences', (tester) async {
      final handle = tester.ensureSemantics();
      await tester.pumpWidget(_host(
          NodeOfferNote(
              note: NodeOfferView(
                  owner: 'maya', host: 'n.example', at: DateTime(2026, 12, 1))),
          const []));
      expect(find.bySemanticsLabel(RegExp(r'their storage box\. Files ')),
          findsOneWidget);
      handle.dispose();
    });
  });

  // S9 BUG F: each choice keeps its own list. A switch that sent only the new
  // mode's list wiped the friends left out, so they got the node after a switch
  // back to All friends.
  group('S9 grants keep both lists', () {
    const both = NodeSharingView(
        mode: 'all', picks: ['maya'], leftOut: ['jonas']);

    Future<_Calls> pumpPrivacy(WidgetTester tester, NodeSharingView v) async {
      final actions = _Calls();
      await tester.pumpWidget(_host(
          const SingleChildScrollView(child: StorageNodePrivacyRows()), [
        ownNodeViewProvider.overrideWithValue(_trusted),
        nodeActionsProvider.overrideWithValue(actions),
        nodeSharingProvider.overrideWithValue(v),
      ]));
      return actions;
    }

    testWidgets('All friends to Picked friends keeps who was left out',
        (tester) async {
      final actions = await pumpPrivacy(tester, both);
      await tester.tap(find.text('Picked friends'));
      await tester.pumpAndSettle();
      expect(actions.calls, ['grants picked picks=[maya] leftOut=[jonas]']);
    });

    testWidgets('Nobody to All friends brings the left-out list back',
        (tester) async {
      final actions = await pumpPrivacy(tester,
          const NodeSharingView(mode: 'none', picks: ['maya'], leftOut: ['jonas']));
      await tester.tap(find.text('All friends'));
      await tester.pumpAndSettle();
      expect(actions.calls, ['grants all picks=[maya] leftOut=[jonas]']);
    });

    testWidgets('the pick dialog saves its list and keeps the other',
        (tester) async {
      final actions = _Calls();
      await tester.pumpWidget(_host(
          Builder(
              builder: (c) => TextButton(
                  onPressed: () => showNodePickDialog(c),
                  child: const Text('open'))),
          [
            nodeActionsProvider.overrideWithValue(actions),
            nodeSharingProvider.overrideWithValue(both),
          ]));
      await tester.tap(find.text('open'));
      await tester.pumpAndSettle();
      await tester.tap(find.text(kNodePickSave));
      await tester.pumpAndSettle();
      expect(actions.calls, ['grants all picks=[maya] leftOut=[jonas]']);
    });

    testWidgets('Stop offering under Picked friends keeps who was left out',
        (tester) async {
      final actions = _Calls();
      await tester.pumpWidget(_host(const NodeLinkSummary(peerId: 'maya'), [
        nodeActionsProvider.overrideWithValue(actions),
        nodeLinkViewProvider.overrideWith(
            (_, _) => const NodeLinkView(weOffer: true, theyAccepted: true)),
        nodeSharingProvider.overrideWithValue(const NodeSharingView(
            mode: 'picked', picks: ['jonas', 'maya'], leftOut: ['ola'])),
      ]));
      await tester.tap(find.text(kNodeStopOffering));
      await tester.pumpAndSettle();
      expect(actions.calls, ['grants picked picks=[jonas] leftOut=[ola]']);
    });
  });

  // S9 BUG B: a node whose address leads into the owner's home network.
  group('S9 home network node', () {
    test("the friend's line says why they can't reach it", () {
      const v = NodeLinkView(
          theyOffer: true, weAccepted: true, weReachTheirs: false, theirNodeHome: true);
      final line = nodeFriendLine(v, 'Maya');
      expect(line.text, nodeFriendHomeLine('Maya'));
      expect(line.tone, NodeTone.problem);
      expect(nodeLinkHasProblem(v), isTrue);
      expect(
          nodeFriendLine(const NodeLinkView(
                  theyOffer: true, weAccepted: true, weReachTheirs: false),
              'Maya').text,
          "You can't reach it from this device.",
          reason: 'any other failure keeps its words');
    });

    test('the health read carries the home network warning', () {
      const h = node_api.OwnNodeHealthFfi(
        answers: true,
        accepting: true,
        reachable: true,
        keyChanged: false,
        homeNetwork: true,
        atMs: 1000,
        queued: 0,
        uploading: 0,
        waiting: 0,
        failed: 0,
      );
      const own = node_api.OwnNodeFfi(
          endpoint: 'https://node.example.org/', nodeId: 'ab', fingerprint: 'ab');
      expect(ownNodeViewFrom(own, h, const []).homeNetwork, isTrue);
      expect(ownNodeViewFrom(own, null, const []).homeNetwork, isFalse);
    });

    // Only friends cannot reach it: a node nobody else may use has nothing to
    // warn about.
    for (final (home, mode, warns) in [
      (true, 'all', true),
      (true, 'picked', true),
      (true, 'none', false),
      (false, 'all', false),
    ]) {
      testWidgets('Settings warns about a home network address: $home $mode',
          (tester) async {
        await tester.pumpWidget(_host(
            const SingleChildScrollView(child: StorageNodeSettingsPage()), [
          ownNodeViewProvider.overrideWithValue(OwnNodeView(
              endpoint: 'https://node.example.org/',
              nodeId: 'ab',
              fingerprint: 'ab',
              health: OwnNodeHealth.ok,
              homeNetwork: home)),
          ownNodeReadFailedProvider.overrideWithValue(false),
          nodeSharingProvider.overrideWithValue(NodeSharingView(mode: mode)),
        ]));
        expect(find.text(kNodeHomeWarning), warns ? findsOneWidget : findsNothing);
      });
    }

    testWidgets('on a phone the warning is the size of the Status line',
        (tester) async {
      await tester.pumpWidget(_host(
          const SettingsDensity(
              touch: true,
              child: SingleChildScrollView(child: StorageNodeSettingsPage())),
          [
            ownNodeViewProvider.overrideWithValue(OwnNodeView(
                endpoint: 'https://node.example.org/',
                nodeId: 'ab',
                fingerprint: 'ab',
                health: OwnNodeHealth.ok,
                checkedAt: DateTime.now(),
                homeNetwork: true)),
            ownNodeReadFailedProvider.overrideWithValue(false),
            nodeSharingProvider
                .overrideWithValue(const NodeSharingView(mode: 'all')),
          ]));
      double? size(Finder f) => tester.widget<Text>(f).style?.fontSize;
      expect(size(find.text(kNodeHomeWarning)),
          size(find.textContaining('Working.')));
    });
  });

  // S9 FINDING C: a friend we have a node for but do not offer it to gets an
  // Offer in their profile (desktop panel, phone sheet).
  group('S9 offer a friend the node', () {
    Future<_Calls> pumpLink(WidgetTester tester, NodeSharingView sharing,
        {NodeLinkView link = const NodeLinkView(),
        OwnNodeView? own = _trusted,
        bool friend = true,
        bool blocked = false,
        Widget child = const NodeLinkSummary(peerId: 'maya')}) async {
      final actions = _Calls();
      await tester.pumpWidget(_host(child, [
        peerBlockedProvider.overrideWith((_, _) => blocked),
        nodeActionsProvider.overrideWithValue(actions),
        nodeLinkViewProvider.overrideWith((_, _) => link),
        nodeSharingProvider.overrideWithValue(sharing),
        ownNodeViewProvider.overrideWithValue(own),
        friendsProvider.overrideWith(
            friend ? _MayaFriend.new : _NoFriends.new),
      ]));
      return actions;
    }

    testWidgets('a friend All friends leaves out gets Offer, which lets them in',
        (tester) async {
      final actions = await pumpLink(tester,
          const NodeSharingView(mode: 'all', picks: ['ola'], leftOut: ['jonas', 'maya']));
      expect(find.text(kNodeYourNode), findsOneWidget);
      expect(find.text(nodeNotOfferedLine('maya')), findsOneWidget);
      await tester.tap(find.text(kNodeOffer));
      await tester.pumpAndSettle();
      expect(actions.calls, ['grants all picks=[ola] leftOut=[jonas]']);
    });

    testWidgets('a friend Picked friends leaves out gets Offer, which picks them',
        (tester) async {
      final actions = await pumpLink(tester,
          const NodeSharingView(mode: 'picked', picks: ['ola'], leftOut: ['jonas']));
      await tester.tap(find.text(kNodeOffer));
      await tester.pumpAndSettle();
      expect(actions.calls, ['grants picked picks=[maya, ola] leftOut=[jonas]']);
    });

    for (final (why, sharing, link, own, friend) in [
      ('Nobody is the choice', const NodeSharingView(mode: 'none'),
          const NodeLinkView(), _trusted, true),
      ('no node', const NodeSharingView(mode: 'all', leftOut: ['maya']),
          const NodeLinkView(), null, true),
      ('not a friend', const NodeSharingView(mode: 'all', leftOut: ['maya']),
          const NodeLinkView(), _trusted, false),
      ('already offered', const NodeSharingView(mode: 'all'),
          const NodeLinkView(weOffer: true), _trusted, true),
      ('still offered while its withdraw is on its way',
          const NodeSharingView(mode: 'all', leftOut: ['maya']),
          const NodeLinkView(weOffer: true), _trusted, true),
      ('granted, the offer on its way', const NodeSharingView(mode: 'all'),
          const NodeLinkView(), _trusted, true),
    ]) {
      testWidgets('no Offer when $why', (tester) async {
        await pumpLink(tester, sharing, link: link, own: own, friend: friend);
        expect(find.text(kNodeOffer), findsNothing);
      });
    }

    // Vitalik, Dec 21: under Nobody a profile shows nothing about our node,
    // whatever lists the other choices keep.
    for (final touch in [false, true]) {
      for (final sharing in const [
        NodeSharingView(mode: 'none'),
        NodeSharingView(mode: 'none', picks: ['ola'], leftOut: ['maya']),
      ]) {
        testWidgets(
            'under Nobody the profile has no row for our node: '
            'touch $touch ${sharing.leftOut}', (tester) async {
          await pumpLink(tester, sharing,
              child: NodeLinkSummary(peerId: 'maya', touch: touch));
          expect(find.text(kNodeYourNode), findsNothing);
          expect(find.byType(HollowButton), findsNothing);
          final ref = ProviderScope.containerOf(
              tester.element(find.byType(NodeLinkSummary)));
          expect(ref.read(nodeLinkShownProvider('maya')), isFalse,
              reason: 'an empty section would be left behind');
        });

        testWidgets(
            "under Nobody the friend's own offer still shows: "
            'touch $touch ${sharing.leftOut}', (tester) async {
          await pumpLink(tester, sharing,
              link: const NodeLinkView(theyOffer: true, weAccepted: true),
              child: NodeLinkSummary(peerId: 'maya', touch: touch));
          expect(find.text(nodeTheirNode('maya')), findsOneWidget);
          expect(find.text(kNodeYourNode), findsNothing);
          final ref = ProviderScope.containerOf(
              tester.element(find.byType(NodeLinkSummary)));
          expect(ref.read(nodeLinkShownProvider('maya')), isTrue);
        });
      }
    }

    for (final (why, link, own, friend, blocked) in [
      ('we have no node', const NodeLinkView(), null, true, false),
      ('they are not a friend', const NodeLinkView(), _trusted, false, false),
      ('they are blocked', const NodeLinkView(), _trusted, true, true),
      ('our offer is still live', const NodeLinkView(weOffer: true), _trusted,
          true, false),
    ]) {
      testWidgets('under Nobody the refusal opens no setting when $why',
          (tester) async {
        await pumpLink(tester, const NodeSharingView(mode: 'none'),
            link: link, own: own, friend: friend, blocked: blocked);
        final ref = ProviderScope.containerOf(
            tester.element(find.byType(NodeLinkSummary)));
        expect(ref.read(nodeForNobodyProvider('maya')), isFalse);
      });
    }

    testWidgets('under Nobody an offer still being withdrawn is one row',
        (tester) async {
      await pumpLink(tester, const NodeSharingView(mode: 'none'),
          link: const NodeLinkView(weOffer: true));
      expect(find.text(kNodeYourNode), findsOneWidget);
    });

    for (final (mode, nobody) in [
      ('none', true),
      ('all', false),
      ('picked', false),
    ]) {
      testWidgets('the composer hears that nobody may use it only then: $mode',
          (tester) async {
        VoidCallback? heard;
        await pumpLink(tester, NodeSharingView(mode: mode, leftOut: const ['maya']),
            child: Consumer(builder: (_, ref, _) {
          heard = openNodeSettingFrom(ref, 'maya', phone: false);
          return const SizedBox();
        }));
        expect(heard != null, nobody);
      });
    }

    for (final (sharing, link, offers) in [
      (const NodeSharingView(mode: 'all', leftOut: ['maya']),
          const NodeLinkView(), true),
      (const NodeSharingView(mode: 'all'), const NodeLinkView(), false),
      // Our offer is still live (its withdraw on its way): nothing to offer.
      (const NodeSharingView(mode: 'all', leftOut: ['maya']),
          const NodeLinkView(weOffer: true), false),
    ]) {
      testWidgets(
          'the composer gets an Offer only when one applies: '
          '${sharing.leftOut} ${link.weOffer} $offers', (tester) async {
        final actions = _Calls();
        Future<void> Function()? offer;
        await tester.pumpWidget(_host(Consumer(builder: (_, ref, _) {
          offer = offerNodeFrom(ref, 'maya');
          return const SizedBox();
        }), [
          nodeActionsProvider.overrideWithValue(actions),
          nodeLinkViewProvider.overrideWith((_, _) => link),
          nodeSharingProvider.overrideWithValue(sharing),
          ownNodeViewProvider.overrideWithValue(_trusted),
          friendsProvider.overrideWith(_MayaFriend.new),
        ]));
        expect(offer != null, offers);
        await offer?.call();
        expect(actions.calls, offers ? ['grants all picks=[] leftOut=[]'] : isEmpty);
      });
    }

    // The toast's Offer outlives the choice it was shown under.
    for (final (why, sharing) in [
      ('Nobody', const NodeSharingView(
          mode: 'none', picks: ['ola'], leftOut: ['maya'])),
      ('All friends, let in meanwhile', const NodeSharingView(mode: 'all')),
      ('Picked friends, picked meanwhile',
          const NodeSharingView(mode: 'picked', picks: ['maya'])),
    ]) {
      testWidgets('an Offer pressed after the choice became $why changes nothing',
          (tester) async {
        final actions = _Calls();
        final choice = StateProvider<NodeSharingView>(
            (_) => const NodeSharingView(mode: 'picked', picks: ['ola']));
        Future<bool> Function()? offer;
        await tester.pumpWidget(_host(Consumer(builder: (_, ref, _) {
          offer ??= offerNodeFrom(ref, 'maya');
          return const SizedBox();
        }), [
          nodeActionsProvider.overrideWithValue(actions),
          nodeLinkViewProvider.overrideWith((_, _) => const NodeLinkView()),
          nodeSharingProvider.overrideWith((ref) => ref.watch(choice)),
          ownNodeViewProvider.overrideWithValue(_trusted),
          friendsProvider.overrideWith(_MayaFriend.new),
        ]));
        ProviderScope.containerOf(tester.element(find.byType(Consumer)))
            .read(choice.notifier)
            .state = sharing;
        await tester.pump();
        expect(await offer!(), isFalse);
        expect(actions.calls, isEmpty);
      });
    }

    testWidgets('the composer Offer works after its chat is gone',
        (tester) async {
      final actions = _Calls();
      final open = StateProvider<bool>((_) => true);
      Future<bool> Function()? offer;
      await tester.pumpWidget(_host(Consumer(builder: (_, ref, _) {
        if (!ref.watch(open)) return const SizedBox();
        return Consumer(builder: (_, ref, _) {
          offer ??= offerNodeFrom(ref, 'maya');
          return const Text('chat');
        });
      }), [
        nodeActionsProvider.overrideWithValue(actions),
        nodeLinkViewProvider.overrideWith((_, _) => const NodeLinkView()),
        nodeSharingProvider.overrideWithValue(
            const NodeSharingView(mode: 'picked', picks: ['ola'])),
        ownNodeViewProvider.overrideWithValue(_trusted),
        friendsProvider.overrideWith(_MayaFriend.new),
      ]));
      ProviderScope.containerOf(tester.element(find.text('chat')))
          .read(open.notifier)
          .state = false;
      await tester.pump();
      expect(find.text('chat'), findsNothing);
      expect(await offer!(), isTrue);
      expect(actions.calls, ['grants picked picks=[maya, ola] leftOut=[]']);
    });

    testWidgets('a screen reader hears who the profile Offer is for',
        (tester) async {
      final semantics = tester.ensureSemantics();
      await pumpLink(tester,
          const NodeSharingView(mode: 'all', leftOut: ['maya']));
      expect(
          tester.getSemantics(find.text(kNodeOffer)),
          isSemantics(
              label: 'Offer your storage box to maya', isButton: true));
      semantics.dispose();
    });

    test('offerability is the one rule both surfaces read', () {
      expect(nodeCanOfferTo(const NodeSharingView(mode: 'all', leftOut: ['m']), 'm'), isTrue);
      expect(nodeCanOfferTo(const NodeSharingView(mode: 'all'), 'm'), isFalse);
      expect(nodeCanOfferTo(const NodeSharingView(mode: 'picked'), 'm'), isTrue);
      expect(nodeCanOfferTo(const NodeSharingView(mode: 'picked', picks: ['m']), 'm'), isFalse);
      expect(nodeCanOfferTo(const NodeSharingView(mode: 'none'), 'm'), isFalse);
    });
  });
}

/// A node that never answers its probe.
class _Failing extends _Calls {
  @override
  Future<NodeProbeView> probe(String endpoint) async =>
      throw Exception('unreachable');
}

class _MayaFriend extends FriendsNotifier {
  @override
  Map<String, FriendInfo> build() => const {
        'maya': FriendInfo(
            peerId: 'maya',
            status: 'accepted',
            direction: '',
            requestedAt: 1,
            updatedAt: 1),
      };
}

class _NoFriends extends FriendsNotifier {
  @override
  Map<String, FriendInfo> build() => const {};
}
