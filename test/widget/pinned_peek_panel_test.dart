// e15-t5b: the pins panel shows pinned posts past this device's window from the peek
// cache, read-only, and says which ones nobody online has or this device may not show.
import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/channel_peek_section.dart';
import 'package:hollow/src/ui/chat/pinned_messages.dart';

import '../helpers/test_app.dart';

class _Quiet implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

const _s = 's1';
const _c = 'c1';

void main() {
  setUpAll(() => RustLib.initMock(api: _Quiet()));

  late BuildContext host;
  late WidgetRef hostRef;
  final asks = <int>[];

  Future<void> pump(WidgetTester tester) async {
    tester.view.physicalSize = const Size(1200, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        peekWindowedProvider.overrideWithValue(() => true),
        pinsSendProvider.overrideWithValue((sid, cid, request, page) async => asks.add(request)),
        peekCloseProvider.overrideWithValue((sid, cid) async {}),
      ]),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Consumer(builder: (context, ref, _) {
            host = context;
            hostRef = ref;
            return const SizedBox.expand();
          }),
        ),
      ),
    ));
  }

  network_api.PeekRowFfi row(String id, String text) => network_api.PeekRowFfi(
        senderId: 'peer',
        text: text,
        timestamp: 1700000000000,
        messageId: id,
        reactions: const [],
      );

  testWidgets('a pinned post past the window shows from the peek; missing ones get their lines', (tester) async {
    await pump(tester);
    final peek = hostRef.read(channelPeekProvider.notifier);
    peek.paneOpened(_s, _c);
    String? jumped;
    showPinnedMessages(
      host,
      serverId: _s,
      channelId: _c,
      pinnedIds: const ['old1', 'gone1', 'gone2'],
      messages: const [],
      preview: (m) => m.text,
      onJump: (id) => jumped = id,
    );
    await tester.pump();
    expect(asks, hasLength(1), reason: 'opening the pins on a windowed device asked nothing');
    peek.onPinnedPage(network_api.NetworkEvent.channelPinnedPage(
      serverId: _s,
      channelId: _c,
      request: asks.single,
      rows: [row('old1', 'the old rules')],
      missing: const ['gone1', 'gone2'],
      end: network_api.PeekEndFfi.done,
      retryMs: 0,
    ) as network_api.NetworkEvent_ChannelPinnedPage);
    await tester.pumpAndSettle();
    expect(find.text('the old rules'), findsOneWidget);
    expect(find.text(PeekCopy.pinsNotAvailable(2)), findsOneWidget);
    expect(find.text(pinnedMissingLine(2)), findsNothing, reason: 'pins the node answered were called further back');
    await tester.tap(find.text('the old rules'));
    await tester.pumpAndSettle();
    expect(hostRef.read(channelPeekProvider)['$_s:$_c']!.rows.single.messageId, 'old1', reason: 'the jump opened no island at the pin');
    expect(jumped, isNull, reason: 'the pane jumped before the island was drawn');
  });

  testWidgets('pins nobody online has say so and offer to try again', (tester) async {
    await pump(tester);
    final peek = hostRef.read(channelPeekProvider.notifier);
    peek.paneOpened(_s, _c);
    showPinnedMessages(host, serverId: _s, channelId: _c, pinnedIds: const ['far'], messages: const [], preview: (m) => m.text, onJump: (_) {});
    await tester.pump();
    peek.onPinnedPage(network_api.NetworkEvent.channelPinnedPage(
      serverId: _s, channelId: _c, request: asks.last, rows: const [], missing: const ['far'], end: network_api.PeekEndFfi.nobody, retryMs: 0,
    ) as network_api.NetworkEvent_ChannelPinnedPage);
    await tester.pumpAndSettle();
    expect(find.text(PeekCopy.pinsNobody), findsOneWidget);
    final before = asks.length;
    await tester.tap(find.text(PeekCopy.tryAgain));
    await tester.pump();
    expect(asks.length, before + 1, reason: 'Try again asked nothing');
    peek.drop(_s, _c);
  });
}
