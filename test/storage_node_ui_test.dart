import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/call_record.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/settings/settings_catalog.dart';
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

  @override
  Future<void> answerOffer(String owner, bool accept) async =>
      calls.add('answer $owner $accept');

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
      atMs: atMs,
      queued: 0,
      uploading: 0,
      waiting: 0,
      failed: 0,
    );

Widget _host(Widget child, List<Override> overrides) => ProviderScope(
      overrides: hollowTestOverrides(extra: [
        storageNodeUiProvider.overrideWithValue(true),
        ...overrides,
      ]),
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
      expect(nodeOwnerLine(v, 'Maya').text, "Your node isn't answering.");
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
      kNodeLimitsNote, kNodeTrustTitle, kNodeTrustBody, kNodeTrustConfirm,
      kNodeKeyChangedTitle, kNodeKeyChangedBody, kNodeKeyChangedConfirm,
      kNodeWhoTitle, kNodeWhoNoNode, kNodePickTitle, kNodePickBody,
      kNodeOffersTitle, kNodeOfferNotificationBody,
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

  test('the storage node page stays out of Settings until it is wired', () {
    expect(
        settingsCategoryShown(SettingsCategory.storageNode, storageNode: false),
        isFalse);
    expect(
        settingsCategoryShown(SettingsCategory.storageNode, storageNode: true),
        isTrue);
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
      expect(find.text('c41d-09e7-aa3b-5f28-16e0-d7c9-4b3a-1f65'),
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
      expect(find.text(_trusted.fingerprint), findsOneWidget);
      expect(find.text(_fresh.fingerprint), findsOneWidget);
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

  testWidgets('with the switch off, no node surface draws, whatever it holds',
      (tester) async {
    await tester.pumpWidget(ProviderScope(
      overrides: [
        nodeLinkViewProvider.overrideWith((_, _) => const NodeLinkView(
            weOffer: true, theyAccepted: true, theirFriendOk: false)),
        nodeForeignOfferProvider.overrideWith((_, _) => true),
      ],
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: const Scaffold(
          body: Column(children: [
            NodeForeignOfferNotice(peerId: 'maya'),
            StorageNodePrivacyRows(),
            NodeLinkWarningDot(peerId: 'maya', child: SizedBox()),
          ]),
        ),
      ),
    ));
    expect(find.byType(Text), findsNothing);
    expect(find.byKey(const ValueKey('node-link-warning-dot')), findsNothing);
  });
}
