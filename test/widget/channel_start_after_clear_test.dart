import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/history_statement.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/archive/shared/archive_history_banner.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';

import '../helpers/test_app.dart';

/// An empty channel this device cleared, or whose history here begins later
/// (a late join), never claims to be the channel's start: other members still
/// hold what came before.
class _Api implements RustLibApi {
  final cleared = <String>{};
  final later = <String>{};
  final reasons = <String, String>{};
  Object? readError;

  @override
  Future<storage_api.ChannelHistoryCoverage?>
      crateApiStorageChannelHistoryCoverage({
    required String serverId,
    required String channelId,
  }) async {
    if (readError != null) throw readError!;
    final key = '$serverId/$channelId';
    final reason = cleared.contains(key)
        ? 'cleared'
        : later.contains(key)
            ? 'joined_later'
            : reasons[key];
    return reason == null
        ? null
        : storage_api.ChannelHistoryCoverage(historyReason: reason);
  }

  @override
  Future<storage_api.ClearedMessages> crateApiStorageClearServerMessages({
    String? serverId,
  }) async {
    cleared.add('$serverId/general');
    return storage_api.ClearedMessages(
        messages: BigInt.one, bytesFreed: BigInt.zero);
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

HistoryStatement historyStatementOf(String reason) =>
    HistoryStatement.fromWire(null, reason)!;

const _beginning = 'This is the beginning of the channel.';
const _clearedLine = 'Older messages were cleared from this device.';
const _laterLine = "Older messages aren't on this device yet.";

Future<ProviderContainer> _pump(WidgetTester tester) async {
  await tester.pumpWidget(
    ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: channelConversationStart('general',
              serverId: 'srv', channelId: 'general'),
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
  return ProviderScope.containerOf(
      tester.element(find.byType(Scaffold)));
}

void main() {
  setUpAll(() => RustLib.initMock(api: _api));
  setUp(() {
    _api.cleared.clear();
    _api.later.clear();
    _api.reasons.clear();
    _api.readError = null;
  });

  testWidgets('a channel never cleared here starts here', (tester) async {
    await _pump(tester);
    expect(find.text('Welcome to #general'), findsOneWidget);
    expect(find.text(_beginning), findsOneWidget);
    expect(find.text(_clearedLine), findsNothing);
  });

  testWidgets('a channel cleared here says so, never that it starts here',
      (tester) async {
    _api.cleared.add('srv/general');
    await _pump(tester);
    expect(find.text('Welcome to #general'), findsOneWidget);
    expect(find.text(_clearedLine), findsOneWidget);
    expect(find.text(_beginning), findsNothing);
  });

  testWidgets('a late joiner lacking older messages says they are not here yet',
      (tester) async {
    _api.later.add('srv/general');
    await _pump(tester);
    expect(find.text('Welcome to #general'), findsOneWidget);
    expect(find.text(_laterLine), findsOneWidget);
    expect(find.text(_beginning), findsNothing);
    expect(find.text(_clearedLine), findsNothing);
  });

  testWidgets('a phone shows the late joiner the same line', (tester) async {
    tester.view.physicalSize = const Size(375, 812);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    _api.later.add('srv/general');
    await _pump(tester);
    expect(find.text(_laterLine), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('a history window says older messages are not kept here',
      (tester) async {
    _api.reasons['srv/general'] = 'window';
    await _pump(tester);
    expect(find.text('Welcome to #general'), findsOneWidget);
    expect(find.text("Older messages aren't kept on this device."), findsOneWidget);
    expect(find.text(_beginning), findsNothing);
    expect(find.text(_clearedLine), findsNothing);
    expect(find.text(_laterLine), findsNothing);
  });

  testWidgets('a server retention says the server keeps no older messages',
      (tester) async {
    _api.reasons['srv/general'] = 'retention';
    await _pump(tester);
    expect(find.text('Welcome to #general'), findsOneWidget);
    expect(find.text("This server doesn't keep older messages."), findsOneWidget);
    expect(find.text("Older messages aren't kept on this device."), findsNothing);
    expect(find.text(_beginning), findsNothing);
  });

  testWidgets('the archive banner names the server for a retention, the device for a window',
      (tester) async {
    expect(
        localHistoryText(historyStatementOf('retention')),
        'This server keeps only recent messages, so older ones may be missing.');
    expect(
        localHistoryText(historyStatementOf('window')),
        'This device keeps only recent messages here, so older ones may be '
        'missing.');
  });

  testWidgets('a reason this build does not know claims nothing about the start',
      (tester) async {
    _api.reasons['srv/general'] = 'something_newer';
    await _pump(tester);
    expect(find.text(_beginning), findsNothing);
  });

  testWidgets('a read that fails claims nothing about the start',
      (tester) async {
    _api.readError = 'Message store is not open';
    await _pump(tester);
    expect(find.text('Welcome to #general'), findsOneWidget);
    expect(find.text(_beginning), findsNothing);
  });

  testWidgets('an open empty channel changes its line when its server is cleared',
      (tester) async {
    final container = await _pump(tester);
    expect(find.text(_beginning), findsOneWidget);
    await container
        .read(storageActionsProvider)
        .clearServerMessages(serverId: 'srv');
    await tester.pumpAndSettle();
    expect(find.text(_clearedLine), findsOneWidget);
    expect(find.text(_beginning), findsNothing);
  });
}
