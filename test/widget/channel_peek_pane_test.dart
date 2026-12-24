// e15-t5: a windowed device scrolls past the rows it keeps and sees older ones from
// another member's copy (the peek): above a divider, read-only, never stored, never
// moving what is on screen, sliding so memory stays bounded however far one reads.
import 'dart:async';
import 'dart:io';
import 'dart:math';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/chat/channel_message_bubble.dart';
import 'package:hollow/src/ui/chat/channel_peek_section.dart';
import 'package:hollow/src/ui/chat/message_action_bar.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _t0 = 1700000000000;
const _key = '$kServerId1:$kChannelId1';

/// This device's rows (kept) and another member's older ones (served to peeks).
class _Db implements RustLibApi {
  final rows = <storage_api.StoredChannelMessage>[];

  /// Rows only another member holds, oldest first, all older than [rows].
  int remote = 0;

  /// The history reason the coverage read gives.
  String reason = 'window';
  final asks = <({int request, bool newer, (int, String)? from})>[];
  int closed = 0;

  /// Asks for the page below the node's hole, one each time the top is reached.
  int tops = 0;

  void fill(int n) {
    final from = rows.length;
    for (var i = from; i < from + n; i++) {
      rows.add(storage_api.StoredChannelMessage(
        id: i,
        serverId: kServerId1,
        channelId: kChannelId1,
        senderId: 'peer${i % 3}',
        text: 'kept $i',
        isMine: false,
        timestamp: _t0 + i * 1000,
        messageId: 'mid$i',
      ));
    }
  }

  @override
  Future<void> crateApiNetworkRequestOlderChannelHistory({required String serverId, required String channelId}) async => tops++;

  @override
  Future<void> crateApiNetworkPeekChannelHistory(
      {required String serverId,
      required String channelId,
      required int request,
      required bool newer,
      int? fromTs,
      String? fromMid}) async {
    asks.add((request: request, newer: newer, from: fromTs == null ? null : (fromTs, fromMid ?? '')));
  }

  @override
  Future<void> crateApiNetworkPeekClosed({required String serverId, required String channelId}) async => closed++;

  int _at(String? mid) => rows.indexWhere((r) => r.messageId == mid);

  @override
  Future<List<storage_api.StoredChannelMessage>> crateApiStorageLoadChannelMessages(
          {required String serverId, required String channelId, required int limit}) async =>
      rows.sublist(max(0, rows.length - limit));

  @override
  Future<List<storage_api.StoredChannelMessage>> crateApiStorageLoadChannelMessagesBefore(
      {required String serverId, required String channelId, required int beforeTs, String? beforeMid, required int limit}) async {
    final end = _at(beforeMid);
    return rows.sublist(max(0, end - limit), max(0, end));
  }

  @override
  Future<List<storage_api.StoredChannelMessage>> crateApiStorageLoadChannelMessagesAfter(
      {required String serverId, required String channelId, required int afterTs, String? afterMid, required int limit}) async {
    final start = _at(afterMid) + 1;
    return rows.sublist(start, min(rows.length, start + limit));
  }

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions({required List<String> messageIds}) async => const [];

  /// The channel's history begins at this device's window (T4).
  @override
  Future<storage_api.ChannelHistoryCoverage> crateApiStorageChannelHistoryCoverage({required String serverId, required String channelId}) async =>
      storage_api.ChannelHistoryCoverage(historyFrom: _t0, historyReason: reason);

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

final _db = _Db();
const _shotKey = Key('peek-shot');

/// Remote row `i` (0 = the oldest), older than every kept row.
network_api.PeekRowFfi _remote(int i) => network_api.PeekRowFfi(
      senderId: 'peer${i % 3}',
      text: 'peeked $i',
      timestamp: _t0 - (_db.remote - i) * 1000,
      messageId: 'rid$i',
      reactions: const [network_api.PeekReactionFfi(emoji: '\u{1f600}', peerId: 'peer1', addedAt: _t0)],
    );

/// The node answering the newest open ask the way a holder would.
void _answer(ProviderContainer c) {
  if (_db.asks.isEmpty) return;
  final a = _db.asks.removeLast();
  _db.asks.clear();
  int idOf((int, String)? k) => k == null ? _db.remote : int.parse(k.$2.substring(3));
  final List<network_api.PeekRowFfi> rows;
  final network_api.PeekEndFfi end;
  if (!a.newer) {
    final below = a.from == null || !a.from!.$2.startsWith('rid') ? _db.remote : idOf(a.from);
    final from = max(0, below - 100);
    rows = [for (var i = from; i < below; i++) _remote(i)];
    end = from == 0 ? network_api.PeekEndFfi.start : network_api.PeekEndFfi.more;
  } else {
    final after = idOf(a.from) + 1;
    final to = min(_db.remote, after + 200);
    rows = [for (var i = after; i < to; i++) _remote(i)];
    end = to == _db.remote ? network_api.PeekEndFfi.joined : network_api.PeekEndFfi.more;
  }
  final next = rows.isEmpty ? null : (a.newer ? rows.last : rows.first);
  c.read(channelPeekProvider.notifier).onPage(network_api.NetworkEvent.channelOlderPage(
        serverId: kServerId1,
        channelId: kChannelId1,
        request: a.request,
        newer: a.newer,
        rows: rows,
        nextTs: next?.timestamp,
        nextMid: next?.messageId,
        end: end,
        retryMs: 0,
      ) as network_api.NetworkEvent_ChannelOlderPage);
}

Future<ProviderContainer> _pump(WidgetTester tester, {required bool phone, ValueNotifier<bool>? show, bool windowed = true}) async {
  tester.view.physicalSize = phone ? const Size(400, 800) : const Size(1280, 800);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  final channel = testChannels[kChannelId1]!;
  Widget pane() => phone
      ? MobileChatRoute(serverId: kServerId1, channelId: channel.channelId, channelName: channel.name)
      : Scaffold(body: ChannelChatPane(serverId: kServerId1, channelId: channel.channelId, channelName: channel.name));
  await tester.pumpWidget(ProviderScope(
    key: UniqueKey(),
    overrides: hollowTestOverrides(extra: [
      selectedServerProvider.overrideWith((_) => kServerId1),
      selectedChannelProvider.overrideWith((_) => kChannelId1),
      channelChatProvider.overrideWith(ChannelChatNotifier.new),
      peekWindowedProvider.overrideWithValue(() => windowed),
    ]),
    child: RepaintBoundary(key: _shotKey, child: MaterialApp(
      debugShowCheckedModeBanner: false,
      theme: HollowThemeData.dark(),
      home: show == null
          ? pane()
          : ValueListenableBuilder<bool>(valueListenable: show, builder: (_, on, _) => on ? pane() : const SizedBox()),
    )),
  ));
  await _settle(tester);
  return ProviderScope.containerOf(tester.element(find.byType(phone ? MobileChatRoute : ChannelChatPane)));
}

Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 4; i++) {
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
  }
}

Future<void> _rest(WidgetTester tester) async {
  await _settle(tester);
  await tester.pump(const Duration(milliseconds: 400));
  await _settle(tester);
}

Finder get _list => find.byType(ScrollablePositionedList);
Finder _row(String id) => find.byKey(ValueKey<Object>(id));

ChannelPeek? _peek(ProviderContainer c) => c.read(channelPeekProvider)[_key];

/// Scroll toward older rows, the node answering every peek, until [done].
Future<void> _up(WidgetTester tester, ProviderContainer c, bool Function() done, {int max = 300, bool rest = false}) async {
  for (var i = 0; i < max && !done(); i++) {
    await tester.drag(_list, const Offset(0, 2500));
    rest ? await _rest(tester) : await _settle(tester);
    _answer(c);
    await _settle(tester);
  }
  expect(done(), isTrue, reason: 'scrolling up never got there');
}

Future<void> _down(WidgetTester tester, ProviderContainer c, bool Function() done, {int max = 300}) async {
  for (var i = 0; i < max && !done(); i++) {
    await tester.drag(_list, const Offset(0, -2500));
    await _rest(tester);
    _answer(c);
    await _settle(tester);
  }
  expect(done(), isTrue, reason: 'scrolling down never got there');
}

/// The id of a message row fully on screen, away from both ends of the viewport.
String _visibleRow(WidgetTester tester) {
  final view = tester.getRect(_list);
  for (final e in find.byWidgetPredicate((w) => w.key is ValueKey<Object> && (w.key! as ValueKey<Object>).value is String &&
      RegExp(r'^(mid|rid)\d+$').hasMatch((w.key! as ValueKey<Object>).value as String)).evaluate()) {
    final id = (e.widget.key! as ValueKey<Object>).value as String;
    final r = tester.getRect(_row(id).first);
    if (r.top > view.top + 100 && r.bottom < view.bottom - 100) return id;
  }
  fail('no message on screen');
}

void main() {
  setUpAll(() {
    RustLib.initMock(api: _db);
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });
  setUp(() {
    _db.rows.clear();
    _db.asks.clear();
    _db.remote = 0;
    _db.closed = 0;
    _db.tops = 0;
    _db.reason = 'window';
  });

  for (final phone in [false, true]) {
    final where = phone ? 'phone' : 'desktop';

    testWidgets('$where: peeked rows sit above the divider over the oldest saved row', (tester) async {
      _db.fill(120);
      _db.remote = 300;
      final c = await _pump(tester, phone: phone);
      await _up(tester, c, () => _row('rid0').evaluate().isNotEmpty);
      expect(_peek(c)!.older, PeekStatus.start);
      expect(find.text('New'), findsNothing, reason: 'a peeked row reads as unread');
      expect(find.text(PeekCopy.start), findsOneWidget, reason: 'the start of the channel is not said');
      for (var i = 0; i < 300 && (find.text(PeekCopy.divider).evaluate().isEmpty || _row('mid0').evaluate().isEmpty); i++) {
        await tester.drag(_list, const Offset(0, -200));
        await _settle(tester);
      }
      expect(find.text(PeekCopy.divider), findsOneWidget);
      expect(tester.getRect(find.text(PeekCopy.divider)).bottom, lessThanOrEqualTo(tester.getRect(_row('mid0').first).top + 1),
          reason: 'the divider is not over the oldest saved row');
      expect(tester.getRect(find.text(PeekCopy.divider)).top, greaterThanOrEqualTo(tester.getRect(_row('rid299').first).bottom - 1),
          reason: 'the divider is not under the newest peeked row');
      final saved = c.read(channelChatProvider)[_key]!;
      expect(saved.where((m) => m.messageId!.startsWith('rid')), isEmpty, reason: 'a peeked row joined the saved rows');
      expect(saved.length, 120);
    });

    testWidgets('$where: loading a peek page moves nothing on screen', (tester) async {
      _db.fill(120);
      _db.remote = 1000;
      final c = await _pump(tester, phone: phone);
      await _up(tester, c, () => (_peek(c)?.rows.length ?? 0) >= 100);
      // The next ask is open; the row on screen stays put when its page lands.
      for (var i = 0; i < 40 && _db.asks.isEmpty; i++) {
        await tester.drag(_list, const Offset(0, 600));
        await _settle(tester);
      }
      expect(_db.asks, isNotEmpty, reason: 'scrolling up asked nothing');
      final id = _visibleRow(tester);
      final before = tester.getRect(_row(id).first).top;
      final rows = _peek(c)!.rows.length;
      _answer(c);
      await _settle(tester);
      expect(_peek(c)!.rows.length, greaterThan(rows), reason: 'no page landed');
      expect(tester.getRect(_row(id).first).top, before, reason: 'a peek page moved the row on screen');
    });

    // The second is more than a window holds.
    for (final n in [5, 2550]) {
      testWidgets('$where: $n posts landing move nothing under a reader of peeked rows', (tester) async {
        _db.fill(120);
        _db.remote = 300;
        final c = await _pump(tester, phone: phone);
        await _up(tester, c, () => (_peek(c)?.rows.length ?? 0) >= 200);
        await _rest(tester);
        final id = _visibleRow(tester);
        expect(id, startsWith('rid'), reason: 'premise');
        final before = tester.getRect(_row(id).first).top;
        final tops = _db.tops;
        _db.fill(n);
        await c.read(channelChatProvider.notifier).mergeFromDb(kServerId1, kChannelId1);
        await _rest(tester);
        expect(_row(id), findsWidgets);
        expect(tester.getRect(_row(id).first).top, before);
        expect(_db.tops, tops + 1, reason: 'a sync lets the node ask below its hole again');
      });
    }

    testWidgets('$where: a peeked row is read-only', (tester) async {
      _db.fill(60);
      _db.remote = 100;
      final c = await _pump(tester, phone: phone);
      await _up(tester, c, () => _row('rid0').evaluate().isNotEmpty);
      final bubble = tester.widget<ChannelMessageBubble>(
          find.ancestor(of: find.text('peeked 0'), matching: find.byType(ChannelMessageBubble)).first);
      expect(bubble.onToggleReaction, isNull, reason: 'a peeked row takes reactions');
      final row = find.ancestor(of: find.text('peeked 0'), matching: find.byType(ChannelMessageBubble)).first;
      expect(find.descendant(of: row, matching: find.byType(HollowChip)), findsNothing, reason: 'a peeked reaction looks pressable');
      expect(find.descendant(of: row, matching: find.byType(HollowBadge)), findsWidgets, reason: 'a peeked reaction is not shown');
      if (!phone) {
        final hover = tester.widget<MessageHoverWrapper>(
            find.ancestor(of: find.text('peeked 0'), matching: find.byType(MessageHoverWrapper)).first);
        expect([hover.onDelete, hover.onReply, hover.onReaction, hover.onPin, hover.onDownload, hover.onEditStart, hover.onReport, hover.onInfo],
            everyElement(isNull), reason: 'a peeked row offers an action');
        expect(hover.onCopy, isNotNull);
      }
      expect(c.read(channelChatProvider)[_key]!.length, 60);
    });

    testWidgets('$where: the slide keeps memory bounded and scrolling back down joins the saved rows', (tester) async {
      _db.fill(120);
      _db.remote = 3000;
      final c = await _pump(tester, phone: phone);
      var most = 0;
      await _up(tester, c, () {
        most = max(most, _peek(c)?.rows.length ?? 0);
        return _row('rid0').evaluate().isNotEmpty;
      }, max: 600, rest: true);
      expect(most, lessThanOrEqualTo(ChannelPeekNotifier.hardRows), reason: 'the cache passed its hard cap');
      expect(_peek(c)!.detached, isTrue, reason: 'reading far back never let the newest peeked rows go');
      expect(_row('mid0'), findsNothing, reason: 'the list showed rows on both sides of rows it lacks');
      await _down(tester, c, () => _peek(c)?.detached == false, max: 600);
      for (var i = 0; i < 300 && _row('mid0').evaluate().isEmpty; i++) {
        await tester.drag(_list, const Offset(0, -400));
        await _settle(tester);
      }
      expect(_row('mid0'), findsOneWidget, reason: 'the saved rows did not come back below the peeked ones');
      expect(_peek(c)!.detached, isFalse);
      final ids = _peek(c)!.rows.map((m) => m.messageId).toList();
      expect(ids.toSet().length, ids.length, reason: 'a peeked row is in memory twice');
      expect(ids.length, lessThanOrEqualTo(ChannelPeekNotifier.hardRows));
    });

    testWidgets('$where: the cache is dropped when the pane closes', (tester) async {
      _db.fill(60);
      _db.remote = 100;
      final show = ValueNotifier(true);
      final c = await _pump(tester, phone: phone, show: show);
      await _up(tester, c, () => (_peek(c)?.rows.length ?? 0) > 0);
      show.value = false;
      await _settle(tester);
      expect(_peek(c), isNull, reason: 'peeked rows outlived the pane');
      expect(_db.closed, greaterThan(0), reason: 'the node kept its peek');
    });
  }

  testWidgets('the windowed empty state offers older messages and shows them', (tester) async {
    _db.remote = 50;
    final c = await _pump(tester, phone: false);
    final button = find.text(PeekCopy.showOlder);
    expect(button, findsOneWidget, reason: 'the windowed empty state offers no older messages');
    await tester.tap(button);
    await _settle(tester);
    expect(_db.asks, isNotEmpty, reason: 'the button asked nothing');
    _answer(c);
    await _settle(tester);
    expect(find.text('peeked 49'), findsOneWidget, reason: 'the peeked rows did not replace the empty state');
    expect(c.read(channelChatProvider)[_key] ?? const <ChannelChatMessage>[], isEmpty);
  });

  testWidgets('one divider sits under the last peeked row, not above a late copy among them', (tester) async {
    ChannelChatMessage m(String id, int at) =>
        ChannelChatMessage(senderId: 'p', text: id, isMe: false, messageId: id, timestamp: DateTime.fromMillisecondsSinceEpoch(_t0 + at));
    final messages = [m('p1', 10), m('late2', 20), m('p3', 30), m('k9', 90)];
    final peek = ChannelPeek(rows: [messages[0], messages[2]]);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Builder(
            builder: (context) => Column(children: [
              for (var i = 0; i < messages.length; i++)
                peekRow(context,
                    serverId: kServerId1,
                    peek: peek,
                    peekIds: {'p1', 'p3'},
                    messages: messages,
                    index: i,
                    row: Text(messages[i].messageId!),
                    onOlderAgain: () {},
                    onNewerAgain: () {}),
            ]),
          ),
        ),
      ),
    ));
    await tester.pump();
    expect(find.byType(PeekDivider), findsOneWidget, reason: 'a divider sat above a late copy among the peeked rows');
    expect(tester.getTopLeft(find.byType(PeekDivider)).dy, greaterThan(tester.getTopLeft(find.text('p3')).dy));
    expect(tester.getTopLeft(find.byType(PeekDivider)).dy, lessThan(tester.getTopLeft(find.text('k9')).dy));
  });

  testWidgets('a device that keeps no window is offered no older messages', (tester) async {
    _db.remote = 50;
    await _pump(tester, phone: false, windowed: false);
    expect(find.text(PeekCopy.showOlder), findsNothing, reason: 'a button that can do nothing was shown');
  });

  testWidgets("a channel the server's retention bounds is offered no older messages", (tester) async {
    _db.remote = 50;
    _db.reason = 'retention';
    await _pump(tester, phone: false);
    expect(find.text(PeekCopy.showOlder), findsNothing, reason: 'the server keeps nothing older, yet older messages were offered');
    expect(find.text("This server doesn't keep older messages."), findsOneWidget);
  });

  testWidgets('the button goes once the node says this channel cannot be peeked', (tester) async {
    _db.remote = 50;
    final c = await _pump(tester, phone: false);
    await tester.tap(find.text(PeekCopy.showOlder));
    await _settle(tester);
    final a = _db.asks.removeLast();
    c.read(channelPeekProvider.notifier).onPage(network_api.NetworkEvent.channelOlderPage(
          serverId: kServerId1,
          channelId: kChannelId1,
          request: a.request,
          newer: false,
          rows: const [],
          nextTs: null,
          nextMid: null,
          end: network_api.PeekEndFfi.unavailable,
          retryMs: 0,
        ) as network_api.NetworkEvent_ChannelOlderPage);
    await _settle(tester);
    expect(find.text(PeekCopy.showOlder), findsNothing, reason: 'the button stayed after the node refused');
  });

  // Screenshots for the review (HOLLOW_SHOTS=1): one PNG per state under
  // HOLLOW_SHOT_DIR, read and judged by hand.
  final shots = Platform.environment['HOLLOW_SHOTS'] == '1';
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ?? 'build/ui_screenshots/channel_peek';
  Future<void> fonts() async {
    final lucide = await rootBundle.load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')..addFont(Future.value(lucide))).load();
    final families = <String, List<ByteData>>{};
    for (final face in Directory('assets/fonts').listSync()) {
      final name = face.uri.pathSegments.last;
      if (!name.endsWith('.ttf')) continue;
      final family = name.startsWith('Onest') ? 'Onest' : name.startsWith('GeistMono') ? 'GeistMono' : null;
      if (family == null) continue;
      families.putIfAbsent(family, () => []).add(ByteData.view(File(face.path).readAsBytesSync().buffer));
    }
    for (final e in families.entries) {
      final loader = FontLoader(e.key);
      for (final b in e.value) {
        loader.addFont(Future.value(b));
      }
      await loader.load();
    }
  }

  Future<void> shoot(WidgetTester tester, String name) async {
    final boundary = tester.renderObject<RenderRepaintBoundary>(find.byKey(_shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      final file = File('$outDir/$name.png')..parent.createSync(recursive: true);
      file.writeAsBytesSync(data!.buffer.asUint8List());
    });
  }

  for (final phone in [false, true]) {
    testWidgets('screenshots (${phone ? 'phone' : 'desktop'})', skip: !shots, (tester) async {
      await tester.runAsync(fonts);
      _db.fill(40);
      _db.remote = 3000;
      final c = await _pump(tester, phone: phone);
      final tag = phone ? 'phone' : 'desktop';
      await _up(tester, c, () => (_peek(c)?.rows.length ?? 0) >= 100);
      for (var i = 0; i < 300 && (find.text(PeekCopy.divider).evaluate().isEmpty || _row('mid0').evaluate().isEmpty); i++) {
        await tester.drag(_list, const Offset(0, -200));
        await _settle(tester);
      }
      await tester.drag(_list, const Offset(0, 150));
      await _settle(tester);
      await shoot(tester, '${tag}_1_divider');
      // Loading older: the spinner at the top.
      for (var i = 0; i < 80; i++) {
        await tester.drag(_list, const Offset(0, 2500));
        await _settle(tester);
      }
      expect(_peek(c)!.older, PeekStatus.loading);
      await tester.pump(const Duration(seconds: 2));
      await shoot(tester, '${tag}_2_loading_older');
      // Nobody online: the line and Try again.
      final a = _db.asks.removeLast();
      _db.asks.clear();
      c.read(channelPeekProvider.notifier).onPage(network_api.NetworkEvent.channelOlderPage(
            serverId: kServerId1, channelId: kChannelId1, request: a.request, newer: false, rows: const [],
            end: network_api.PeekEndFfi.nobody, retryMs: 0) as network_api.NetworkEvent_ChannelOlderPage);
      await _settle(tester);
      await tester.drag(_list, const Offset(0, 300));
      await _settle(tester);
      expect(find.textContaining('New'), findsNothing, reason: 'a peeked row reads as unread');
      await shoot(tester, '${tag}_3_nobody');
    });
  }

  testWidgets('screenshots (empty state)', skip: !shots, (tester) async {
    await tester.runAsync(fonts);
    _db.remote = 50;
    await _pump(tester, phone: false);
    await tester.pump(const Duration(seconds: 1));
    await shoot(tester, 'desktop_4_empty_window');
  });

  testWidgets('screenshots (detached gap)', skip: !shots, (tester) async {
    await tester.runAsync(fonts);
    _db.fill(40);
    _db.remote = 3000;
    final c = await _pump(tester, phone: false);
    await _up(tester, c, () => _peek(c)?.detached == true, max: 600, rest: true);
    for (var i = 0; i < 300 && find.text(PeekCopy.divider).evaluate().isEmpty; i++) {
      await tester.drag(_list, const Offset(0, -2500));
      await _settle(tester);
    }
    await tester.pump(const Duration(seconds: 2));
    await shoot(tester, 'desktop_5_gap');
  });
}
