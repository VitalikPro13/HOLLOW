import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/history_statement.dart';
import 'package:hollow/src/core/providers/archive_provider.dart';
import 'package:hollow/src/core/time_labels.dart';
import 'package:hollow/src/rust/api/archive.dart' as archive_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/archive/archive_message_viewer.dart';
import 'package:hollow/src/ui/archive/shared/archive_history_banner.dart';
import 'package:hollow/src/ui/archive/shared/imported_archive_prep.dart';
import 'package:hollow/src/ui/mobile/mobile_archive_viewer_route.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/storage_settings_cards.dart';

import '../helpers/test_app.dart';

/// T4's Message history setting and the archive's check line: "Checked against
/// one member's copy on DATE", with "for messages from DATE2 on" when the
/// comparison started after the oldest message the viewer lists.
class _Api implements RustLibApi {
  storage_api.HistoryCheck? check;
  int? window;
  final setTo = <int?>[];

  @override
  Future<storage_api.HistoryCheck?> crateApiStorageChannelHistoryCheck({
    required String serverId,
    required String channelId,
  }) async =>
      check;

  @override
  Future<storage_api.ChannelHistoryCoverage?>
      crateApiStorageChannelHistoryCoverage({
    required String serverId,
    required String channelId,
  }) async =>
          null;

  @override
  Future<int?> crateApiStorageHistoryWindow() async => window;

  @override
  Future<storage_api.HistoryWindowChange> crateApiStorageSetHistoryWindow(
      {int? days}) async {
    setTo.add(days);
    final narrowed = days != null && (window == null || days < window!);
    final widened = window != null && (days == null || days > window!);
    window = days;
    return storage_api.HistoryWindowChange(narrowed: narrowed, widened: widened);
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

/// Oct 19 and Nov 20, 2026 at noon UTC, so every time zone reads the same day.
const _rowMs = 1792411200000;
const _atMs = 1795176000000;
final _rowDay = DateTime.fromMillisecondsSinceEpoch(_rowMs);
final _atDay = DateTime.fromMillisecondsSinceEpoch(_atMs);

String _whole() => "Checked against one member's copy on ${dateWithYearLabel(_atDay)}.";

String _from(DateTime from) => "Checked against one member's copy on "
    '${dateWithYearLabel(_atDay)}, for messages from ${dateWithYearLabel(from)} on.';

ChannelChatMessage _row(String id) => ChannelChatMessage(
      senderId: 'alice',
      text: 'hello $id',
      timestamp: _rowDay,
      messageId: id,
      isMe: false,
    );

Future<void> _pump(WidgetTester tester, Widget child,
    {List<Override> overrides = const [], required Size size, bool scroll = false}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  // A fresh tree per pump: a reused scope would keep the last answers.
  await tester.pumpWidget(const SizedBox());
  await tester.pumpWidget(
    ProviderScope(
      overrides: [...hollowTestOverrides(), ...overrides],
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(body: scroll ? SingleChildScrollView(child: child) : child),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

List<Override> _inApp() => [
      archiveChannelMessagesProvider.overrideWith((ref, key) async => [_row('m1')]),
      archiveChannelListProvider.overrideWith((ref) async => const []),
      archiveSelectedChannelProvider.overrideWith((ref) => 'srv:general'),
    ];

void main() {
  setUpAll(() => RustLib.initMock(api: _api));
  setUp(() {
    _api.check = null;
    _api.window = null;
    _api.setTo.clear();
  });

  group('the check line', () {
    test('both forms, never "complete" or "verified", no em dash', () {
      final whole = HistoryCheck(from: _rowDay, at: _atDay);
      expect(checkLineText(whole, _rowDay), _whole(), reason: 'from at the oldest row');
      expect(checkLineText(whole, null), _whole(), reason: 'nothing listed');
      final later = _rowDay.add(const Duration(days: 3));
      final part = HistoryCheck(from: later, at: _atDay);
      expect(checkLineText(part, _rowDay), _from(later));
      for (final text in [checkLineText(whole, _rowDay), checkLineText(part, _rowDay)]) {
        expect(text, isNot(matches(RegExp('complete|verified|—'))));
      }
      expect(HistoryCheck.fromWire(_atMs, _rowMs), isNull, reason: 'a check from after its own date');
      expect(HistoryCheck.fromWire(null, _atMs), isNull, reason: 'one date alone');
      expect(historyNotices(null, null), isNull);
      expect(historyNotices('a.', 'b.'), 'a. b.');
    });

    testWidgets('check_line_desktop_and_phone', (tester) async {
      _api.check = const storage_api.HistoryCheck(from: _rowMs, at: _atMs);
      await _pump(tester, const ArchiveMessageViewer(), overrides: _inApp(), size: const Size(1280, 800));
      expect(find.text(_whole()), findsOneWidget);

      final later = _rowMs + 3 * 24 * 3600 * 1000;
      _api.check = storage_api.HistoryCheck(from: later, at: _atMs);
      await _pump(
        tester,
        const MobileArchiveViewerRoute(serverId: 'srv', channelId: 'general'),
        overrides: _inApp(),
        size: const Size(375, 812),
      );
      expect(find.text(_from(DateTime.fromMillisecondsSinceEpoch(later))), findsOneWidget);
      expect(tester.takeException(), isNull);
    });

    testWidgets('a channel with no check shows no line', (tester) async {
      await _pump(tester, const ArchiveMessageViewer(), overrides: _inApp(), size: const Size(1280, 800));
      expect(find.byType(ArchiveHistoryBanner), findsNothing);
    });

    test('an imported archive states its check, per channel on a server', () {
      archive_api.ArchiveVerifyResult verify({int? from, int? at, List<archive_api.ArchiveChannelInfoFfi> channels = const []}) =>
          archive_api.ArchiveVerifyResult(
            archiveType: channels.isEmpty ? 'channel' : 'server',
            exporterPeerId: '12D3KooWexporter',
            exportTimestamp: _atMs,
            messageCount: 1,
            archiveSignatureValid: true,
            messagesWithValidSig: 0,
            messagesWithInvalidSig: 0,
            messagesWithoutSig: 1,
            participantIds: const ['alice'],
            serverId: 'srv',
            channelId: channels.isEmpty ? 'general' : null,
            channelName: channels.isEmpty ? 'general' : null,
            channels: channels,
            historyCheckedFrom: from,
            historyCheckedAt: at,
          );
      archive_api.ArchiveData data(archive_api.ArchiveVerifyResult v) => archive_api.ArchiveData(
            archiveType: v.archiveType,
            exporterPeerId: v.exporterPeerId,
            exportTimestamp: v.exportTimestamp,
            fileMode: 'placeholder',
            serverId: 'srv',
            channelId: v.channelId,
            channelName: v.channelName,
            channels: v.channels,
            participants: const ['alice'],
            messages: [
              archive_api.ArchiveMessageFfi(
                messageId: 'm1',
                senderId: 'alice',
                text: 'hello',
                timestamp: _rowMs,
                channelId: v.archiveType == 'server' ? 'general' : null,
                reactions: const [],
              ),
            ],
            edits: const [],
            deletions: const [],
            reactionRemovals: const [],
            pubkeys: const [],
            files: const [],
            verification: v,
          );
      ImportedArchivePrep prep(archive_api.ArchiveData d) => prepareImportedArchive(
            data: d,
            localPeerId: 'me',
            filterSender: null,
            selectedChannelId: d.archiveType == 'server' ? 'general' : null,
            displayNameOf: (id) => id,
          );
      expect(prep(data(verify(from: _rowMs - 1000, at: _atMs))).historyText, _whole());
      final later = _rowMs + 3 * 24 * 3600 * 1000;
      expect(prep(data(verify(from: later, at: _atMs))).historyText, _from(DateTime.fromMillisecondsSinceEpoch(later)));
      expect(prep(data(verify())).historyText, isNull);
      final server = verify(channels: [
        const archive_api.ArchiveChannelInfoFfi(
            channelId: 'general', channelName: 'general', messageCount: 1, historyCheckedFrom: _rowMs, historyCheckedAt: _atMs),
      ]);
      expect(prep(data(server)).historyText, _whole());
    });
  });

  group('the Message history setting', () {
    testWidgets('a narrower window asks first, a wider one does not', (tester) async {
      await _pump(tester, const StorageHistorySection(), size: const Size(1280, 800), scroll: true);
      expect(find.text('Every server message stays on this device.'), findsOneWidget);
      await tester.tap(find.text('30 days'));
      await tester.pumpAndSettle();
      expect(find.text('Keep only the last 30 days?'), findsOneWidget);
      expect(_api.setTo, isEmpty, reason: 'it narrowed before the confirm');
      await tester.tap(find.text('Keep 30 days'));
      await tester.pumpAndSettle();
      expect(_api.setTo, [30]);
      expect(find.text('Only the last 30 days stay on this device. Other members keep theirs.'), findsOneWidget);

      await tester.tap(find.text('All'));
      await tester.pumpAndSettle();
      expect(find.text('Keep only the last 30 days?'), findsNothing);
      expect(_api.setTo, [30, null], reason: 'a wider window asked to confirm');
      expect(tester.takeException(), isNull);
      // The toast's own timer.
      await tester.pump(const Duration(seconds: 6));
    });

    testWidgets('a cancelled narrow keeps the window', (tester) async {
      _api.window = 90;
      await _pump(tester, const SettingsDensity(touch: true, child: StorageHistorySection()), size: const Size(375, 812), scroll: true);
      await tester.tap(find.text('1 week'));
      await tester.pumpAndSettle();
      expect(find.text('Keep only the last week?'), findsOneWidget);
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      expect(_api.setTo, isEmpty);
      expect(find.text('Only the last 90 days stay on this device. Other members keep theirs.'), findsOneWidget);
    });
  });
}
