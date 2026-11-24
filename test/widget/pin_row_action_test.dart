// e15-t5b review 5: a channel row offers Unpin only when the node says it is the pin. A row
// kept under a pinned id that is not the pin offers no pin action at all: an unpin there
// would take down the real pin, a re-pin would bind the row's author to it.
import 'dart:async';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/pinned_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/chat/message_action_bar.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _key = '$kServerId1:$kChannelId1';

/// The node: three kept rows, two of them under pinned ids; the pin calls it took.
class _Node implements RustLibApi {
  final pins = ['mid1', 'mid2'];
  final calls = <String>[];

  @override
  Future<List<String>> crateApiCrdtGetPinnedMessages({required String serverId, required String channelId}) async => pins;

  @override
  Future<int> crateApiCrdtGetMyPermissions({required String serverId}) async => Permission.all;

  @override
  Future<void> crateApiCrdtPinMessage({required String serverId, required String channelId, required String messageId}) async =>
      calls.add('pin $messageId');

  @override
  Future<void> crateApiCrdtUnpinMessage({required String serverId, required String channelId, required String messageId}) async =>
      calls.add('unpin $messageId');

  @override
  Future<List<storage_api.StoredChannelMessage>> crateApiStorageLoadChannelMessages(
          {required String serverId, required String channelId, required int limit}) async =>
      [
        for (var i = 0; i < 3; i++)
          storage_api.StoredChannelMessage(
            id: i,
            serverId: kServerId1,
            channelId: kChannelId1,
            senderId: 'peer$i',
            text: 'kept $i',
            isMine: false,
            timestamp: 1700000000000 + i * 1000,
            messageId: 'mid$i',
          ),
      ].sublist(0, min(3, limit));

  @override
  Future<List<storage_api.StoredChannelMessage>> crateApiStorageLoadChannelMessagesBefore(
          {required String serverId, required String channelId, required int beforeTs, String? beforeMid, required int limit}) async =>
      const [];

  @override
  Future<storage_api.ChannelHistoryCoverage> crateApiStorageChannelHistoryCoverage({required String serverId, required String channelId}) async =>
      const storage_api.ChannelHistoryCoverage(historyFrom: 1700000000000, historyReason: 'window');

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions({required List<String> messageIds}) async => const [];

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

void main() {
  final node = _Node();
  setUpAll(() => RustLib.initMock(api: node));

  group('pinActionOf', () {
    test('Pin for a row not pinned, Unpin only for the shown pin', () {
      expect(pinActionOf(const ['a'], const {}, 'b'), PinAction.pin);
      expect(pinActionOf(const ['a'], const {}, 'a'), PinAction.unpin);
      expect(pinActionOf(const ['a'], const {'a'}, 'a'), PinAction.none, reason: 'a row that is not the pin offered an action');
      expect(pinActionOf(const ['a'], null, 'a'), PinAction.none, reason: 'a pinned row was judged before the node said');
    });
  });

  group('the verdict cache', () {
    late Set<String> notShown;
    late ProviderContainer c;
    setUp(() {
      notShown = {'m2'};
      c = ProviderContainer(overrides: [pinNotShownReadProvider.overrideWithValue((sid, cid) async => notShown)]);
      addTearDown(c.dispose);
    });

    test('a pin event reads the verdict again and an unpin forgets it', () async {
      final sub = c.listen(pinRowActionProvider(('s:c', 'm2')), (_, _) {});
      addTearDown(sub.close);
      c.read(pinnedProvider.notifier).applyPin('s', 'c', 'm2');
      await pumpEventQueue();
      expect(sub.read(), PinAction.none);
      notShown = {};
      c.read(pinnedProvider.notifier).applyPin('s', 'c', 'm1');
      await pumpEventQueue();
      expect(sub.read(), PinAction.unpin, reason: 'a newer verdict was not read');
      c.read(pinNotShownProvider.notifier).state = {'s:c': {'m2'}};
      c.read(pinnedProvider.notifier).applyUnpin('s', 'c', 'm2');
      expect(c.read(pinNotShownProvider)['s:c'], isEmpty, reason: 'an unpinned id stayed judged as not the pin');
    });

    test('a tap acts on the verdict read at the tap', () async {
      c.read(pinnedProvider.notifier).state = {'s:c': ['m2']};
      notShown = {};
      await c.read(pinNotShownProvider.notifier).load('s', 'c');
      notShown = {'m2'};
      expect(await c.read(pinNotShownProvider.notifier).actionNow('s', 'c', 'm2'), PinAction.none,
          reason: 'a tap acted on a stale verdict');
    });
  });

  testWidgets('a row kept under a pinned id that is not the pin offers no pin action', (tester) async {
    tester.view.physicalSize = const Size(1280, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    var notShown = {'mid2'};
    final channel = testChannels[kChannelId1]!;
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        selectedServerProvider.overrideWith((_) => kServerId1),
        selectedChannelProvider.overrideWith((_) => kChannelId1),
        channelChatProvider.overrideWith(ChannelChatNotifier.new),
        peekWindowedProvider.overrideWithValue(() => false),
        pinNotShownReadProvider.overrideWithValue((sid, cid) async => notShown),
      ]),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(body: ChannelChatPane(serverId: kServerId1, channelId: kChannelId1, channelName: channel.name)),
      ),
    ));
    for (var i = 0; i < 6; i++) {
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 100));
    }
    final c = ProviderScope.containerOf(tester.element(find.byType(ChannelChatPane)));
    expect(c.read(pinnedProvider)[_key], ['mid1', 'mid2'], reason: 'precondition: the pins loaded');
    MessageHoverWrapper hover(String text) =>
        tester.widget<MessageHoverWrapper>(find.ancestor(of: find.text(text), matching: find.byType(MessageHoverWrapper)).first);
    expect(hover('kept 0').isPinned, isFalse);
    expect(hover('kept 0').onPin, isNotNull, reason: 'a row not pinned cannot be pinned');
    expect(hover('kept 1').isPinned, isTrue, reason: 'the shown pin offers no Unpin');
    expect(hover('kept 1').onPin, isNotNull);
    expect(hover('kept 2').isPinned, isFalse, reason: 'a row that is not the pin offers Unpin');
    expect(hover('kept 2').onPin, isNull, reason: 'a row that is not the pin offers a pin action');

    // The node's verdict moves before the tap lands: the tap does nothing.
    final tap = hover('kept 1').onPin!;
    notShown = {'mid1', 'mid2'};
    tap();
    await tester.pump(const Duration(milliseconds: 100));
    expect(node.calls, isEmpty, reason: 'an unpin went out from a row the node no longer calls the pin');
    expect(hover('kept 1').onPin, isNull, reason: 'the menu kept a stale verdict');
    notShown = {'mid2'};
    tap();
    await tester.pump(const Duration(milliseconds: 100));
    expect(node.calls, ['unpin mid1']);
  });
}
