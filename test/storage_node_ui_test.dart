import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/settings/settings_catalog.dart';
import 'package:hollow/src/ui/storage_node/node_offer_card.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';
import 'package:hollow/src/ui/storage_node/storage_node_privacy.dart';

/// Storage nodes S8: what the node screens say, and that nothing shows before
/// their wiring lands.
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

  test('the fingerprint is the node id in groups of four', () {
    expect(nodeFingerprint('7f3ac1e09b2d48f6a5c3e71d0b9f42a8'),
        '7f3a-c1e0-9b2d-48f6-a5c3-e71d-0b9f-42a8');
  });

  test('every node string: no em dash, no colon standing in for one', () {
    const now = 0;
    final at = DateTime.fromMillisecondsSinceEpoch(now);
    final strings = <String>[
      kNodePageTitle, kNodeIntro, kNodeNotConnected, kNodeAddressLabel,
      kNodeTokenLabel, kNodeTokenHint, kNodeSetupNote, kNodeConnect,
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
            OwnNodeView(endpoint: 'https://n.example', nodeId: 'ab', health: h,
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
    expect(settingsCategoryShown(SettingsCategory.storage, storageNode: false),
        isTrue);
  });

  testWidgets('with the switch off, no node surface draws, whatever it holds',
      (tester) async {
    await tester.pumpWidget(ProviderScope(
      overrides: [
        ownNodeViewProvider.overrideWithValue(
            const OwnNodeView(endpoint: 'https://n.example', nodeId: 'ab')),
        nodeLinkViewProvider.overrideWith((_, _) =>
            const NodeLinkView(weOffer: true, theyAccepted: true)),
        nodeOfferViewProvider
            .overrideWith((_, m) => NodeOfferView(owner: m, host: 'n.example')),
        nodeForeignOfferProvider.overrideWith((_, _) => true),
      ],
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: const Scaffold(
          body: Column(children: [
            NodeOfferCard(peerId: 'maya'),
            NodeForeignOfferNotice(peerId: 'maya'),
            StorageNodePrivacyRows(),
          ]),
        ),
      ),
    ));
    expect(find.byType(Text), findsNothing);
    final container = ProviderScope.containerOf(
        tester.element(find.byType(NodeOfferCard)));
    expect(container.read(nodeLinkShownProvider('maya')), isFalse);
  });

  test('with the switch on, the link shows only where a node is offered', () {
    final container = ProviderContainer(overrides: [
      storageNodeUiProvider.overrideWithValue(true),
      nodeLinkViewProvider
          .overrideWith((_, m) => m == 'maya' ? const NodeLinkView(theyOffer: true) : null),
    ]);
    addTearDown(container.dispose);
    expect(container.read(nodeLinkShownProvider('maya')), isTrue);
    expect(container.read(nodeLinkShownProvider('jonas')), isFalse);
  });
}
