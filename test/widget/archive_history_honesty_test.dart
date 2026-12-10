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
import 'package:hollow/src/ui/archive/imported_archives_view.dart';
import 'package:hollow/src/ui/archive/shared/archive_history_banner.dart';
import 'package:hollow/src/ui/archive/shared/imported_archive_prep.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/dialogs/export_archive_dialog.dart';
import 'package:hollow/src/ui/mobile/mobile_archive_viewer_route.dart';
import 'package:hollow/src/ui/mobile/mobile_imported_archive_viewer_route.dart';

import '../helpers/test_app.dart';

/// An archive, an export or a viewer says where a channel's history BEGINS when
/// the device does not hold the whole channel (HISTORY_SYNC_PLAN section 5): this
/// device's own copy from `channel_history_coverage`, an imported archive from
/// what its manifest states, always as that archive's claim.
class _Api implements RustLibApi {
  final coverage = <String, storage_api.ChannelHistoryCoverage>{};
  final failing = <String>{};
  final asked = <String>[];
  Duration? delay;

  @override
  Future<storage_api.ChannelHistoryCoverage?>
      crateApiStorageChannelHistoryCoverage({
    required String serverId,
    required String channelId,
  }) async {
    final key = '$serverId/$channelId';
    asked.add(key);
    if (delay case final d?) await Future<void>.delayed(d);
    if (failing.contains(key)) throw 'Lock poisoned';
    return coverage[key];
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

/// Oct 19, 2026 at noon UTC, so every time zone reads the same day.
const _fromMs = 1792411200000;
final _date = dateWithYearLabel(DateTime.fromMillisecondsSinceEpoch(_fromMs));

storage_api.ChannelHistoryCoverage _cov(String reason, {int? from = _fromMs}) =>
    storage_api.ChannelHistoryCoverage(historyFrom: from, historyReason: reason);

ChannelChatMessage _row(String id) => ChannelChatMessage(
      senderId: 'alice',
      text: 'hello $id',
      timestamp: DateTime.fromMillisecondsSinceEpoch(_fromMs + 60000),
      messageId: id,
      isMe: false,
    );

archive_api.ArchiveVerifyResult _verify({
  required String type,
  int? from,
  String? reason,
  List<archive_api.ArchiveChannelInfoFfi> channels = const [],
}) =>
    archive_api.ArchiveVerifyResult(
      archiveType: type,
      exporterPeerId: '12D3KooWexporter',
      exportTimestamp: _fromMs,
      messageCount: 1,
      archiveSignatureValid: true,
      messagesWithValidSig: 0,
      messagesWithInvalidSig: 0,
      messagesWithoutSig: 1,
      participantIds: const ['alice'],
      serverId: 'srv',
      channelId: type == 'channel' ? 'general' : null,
      channelName: type == 'channel' ? 'general' : null,
      serverName: type == 'server' ? 'Srv' : null,
      channels: channels,
      historyFrom: from,
      historyReason: reason,
    );

archive_api.ArchiveData _data(archive_api.ArchiveVerifyResult v) =>
    archive_api.ArchiveData(
      archiveType: v.archiveType,
      exporterPeerId: v.exporterPeerId,
      exportTimestamp: v.exportTimestamp,
      fileMode: 'placeholder',
      serverId: 'srv',
      channelId: v.channelId,
      channelName: v.channelName,
      serverName: v.serverName,
      channels: v.channels,
      participants: const ['alice'],
      messages: [
        archive_api.ArchiveMessageFfi(
          messageId: 'm1',
          senderId: 'alice',
          text: 'hello',
          timestamp: _fromMs + 60000,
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

archive_api.ArchiveChannelInfoFfi _info(String id, {int? from, String? reason}) =>
    archive_api.ArchiveChannelInfoFfi(
      channelId: id,
      channelName: id,
      messageCount: 1,
      historyFrom: from,
      historyReason: reason,
    );

ImportedArchivePrep _prep(archive_api.ArchiveData data, {String? channel}) =>
    prepareImportedArchive(
      data: data,
      localPeerId: 'me',
      filterSender: null,
      selectedChannelId: channel,
      displayNameOf: (id) => id,
    );

Future<void> _pumpApp(WidgetTester tester, Widget child,
    {List<Override> overrides = const [], Size? size}) async {
  if (size != null) {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
  }
  await tester.pumpWidget(
    ProviderScope(
      overrides: [...hollowTestOverrides(), ...overrides],
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(body: child),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

/// Opens the export dialog from a button, as the Archive does.
Future<void> _openExport(WidgetTester tester,
    {bool isDm = false,
    bool isServer = false,
    String? channelId,
    List<Map<String, String>>? channels,
    Size? size}) async {
  await _pumpApp(
    tester,
    Builder(
      builder: (context) => TextButton(
        onPressed: () => showExportArchiveDialog(
          context,
          isDm: isDm,
          isServer: isServer,
          peerId: isDm ? 'bob' : null,
          serverId: isDm ? null : 'srv',
          channelId: channelId,
          channelName: channelId,
          serverName: 'Srv',
          channels: channels,
          name: 'general',
          messageCount: 3,
        ),
        child: const Text('open'),
      ),
    ),
    size: size,
  );
  await tester.tap(find.text('open'));
  await tester.pumpAndSettle();
}

class _Paths extends ImportedArchivePathsNotifier {
  @override
  Future<List<String>> build() async => ['/tmp/x.hollow-archive'];
}

List<Override> _imported(archive_api.ArchiveData data) => [
      importedArchivePathsProvider.overrideWith(_Paths.new),
      selectedImportedArchiveProvider
          .overrideWith((ref) => '/tmp/x.hollow-archive'),
      importedArchiveDataProvider.overrideWith((ref, path) async => data),
      importedArchiveVerifyProvider
          .overrideWith((ref, path) async => data.verification),
    ];

List<Override> _inApp() => [
      archiveChannelMessagesProvider
          .overrideWith((ref, key) async => [_row('m1')]),
      archiveChannelListProvider.overrideWith((ref) async => const []),
      archiveSelectedChannelProvider.overrideWith((ref) => 'srv:general'),
    ];

void main() {
  setUpAll(() => RustLib.initMock(api: _api));
  setUp(() {
    _api.coverage.clear();
    _api.failing.clear();
    _api.asked.clear();
    _api.delay = null;
  });

  group('the copy', () {
    test('this device states its own copy, by reason, with and without a date',
        () {
      expect(
          localHistoryText(HistoryStatement.fromWire(_fromMs, 'cleared')!),
          'This device holds this channel from $_date on. Older messages were '
          'cleared here, so some may be missing.');
      expect(
          localHistoryText(HistoryStatement.fromWire(_fromMs, 'joined_later')!),
          "This device holds this channel from $_date on. Older messages "
          "haven't all arrived yet, so some may be missing.");
      expect(localHistoryText(HistoryStatement.fromWire(null, 'cleared')!),
          'Older messages were cleared from this device, so some may be '
          'missing.');
      expect(
          localHistoryText(HistoryStatement.fromWire(null, 'joined_later')!),
          "Older messages haven't all arrived on this device yet, so some may "
          'be missing.');
    });

    // Rows older than the date can sit in the list under the banner (a slow
    // clock's post the floor accepts, an early page of the fill), so no copy
    // about this device's own rows or its export says they are not there.
    test('this device never says older messages are absent', () {
      for (final reason in ['cleared', 'joined_later', 'window', 'other']) {
        for (final from in [_fromMs, null]) {
          final s = HistoryStatement.fromWire(from, reason)!;
          for (final text in [localHistoryText(s), channelExportNoticeText(s)]) {
            expect(text, contains('may be missing'), reason: '$reason $from');
            expect(text, isNot(matches(RegExp(r"aren't|are not|not here"))),
                reason: text);
            expect(text, isNot(contains('missing them')), reason: text);
            expect(text, isNot(contains('—')));
          }
        }
      }
    });

    test('an imported archive always speaks as the archive, never this device',
        () {
      for (final reason in ['cleared', 'joined_later', 'window', 'other']) {
        for (final from in [_fromMs, null]) {
          final text =
              importedHistoryText(HistoryStatement.fromWire(from, reason)!);
          expect(text, startsWith('This archive says'), reason: '$reason $from');
          expect(text, isNot(contains('This device')));
          expect(text, contains('may be missing'));
          expect(text, isNot(contains('—')));
        }
      }
      expect(
          importedHistoryText(HistoryStatement.fromWire(_fromMs, 'cleared')!),
          'This archive says the device that made it held this channel from '
          '$_date on, as older messages had been cleared there. Earlier '
          'messages may be missing.');
    });

    test('a reason this build does not know reads as other, never as whole',
        () {
      expect(HistoryStatement.fromWire(null, null), isNull);
      expect(HistoryStatement.fromWire(_fromMs, 'from_a_newer_build')!.reason,
          HistoryReason.other);
      expect(HistoryStatement.fromWire(null, 'window')!.reason,
          HistoryReason.window);
    });

    test('a server export names a few channels, then a count', () {
      expect(serverExportNoticeText(['general']),
          "This device doesn't hold #general from the start, so the archive "
          'may be missing older messages there. The archive notes where it '
          'begins.');
      expect(serverExportNoticeText(['a', 'b', 'c']), contains('#a, #b and #c'));
      expect(serverExportNoticeText(['a', 'b', 'c', 'd', 'e']),
          contains('#a, #b and 3 more'));
    });
  });

  group('the export dialog', () {
    testWidgets('a channel this device cleared says so before the export',
        (tester) async {
      _api.coverage['srv/general'] = _cov('cleared');
      await _openExport(tester, channelId: 'general');
      expect(
          find.text('This device holds this channel from $_date on. Older '
              'messages were cleared here, so the archive may be missing '
              'some.'),
          findsOneWidget);
      expect(find.text('Export and sign'), findsOneWidget);
    });

    testWidgets('a late joiner says older messages may still be missing',
        (tester) async {
      _api.coverage['srv/general'] = _cov('joined_later', from: null);
      await _openExport(tester, channelId: 'general');
      expect(
          find.text("Older messages in this channel haven't all arrived on "
              'this device yet, so the archive may be missing some.'),
          findsOneWidget);
    });

    testWidgets('a channel whose read failed is never taken as whole',
        (tester) async {
      _api.failing.add('srv/general');
      await _openExport(tester, channelId: 'general');
      expect(find.text(channelExportUnknownText), findsOneWidget);
    });

    testWidgets('one failed read keeps the channels known to begin later',
        (tester) async {
      _api.coverage['srv/general'] = _cov('cleared');
      _api.failing.add('srv/memes');
      await _openExport(tester, isServer: true, channels: [
        {'channel_id': 'general', 'channel_name': 'general'},
        {'channel_id': 'memes', 'channel_name': 'memes'},
        {'channel_id': 'whole', 'channel_name': 'whole'},
      ]);
      expect(find.text(serverExportNoticeText(['general', 'memes'])),
          findsOneWidget,
          reason: 'a known partial channel vanished, or a failed one read as '
              'whole');
    });

    testWidgets('the dialog opens with its notice in place',
        (tester) async {
      _api.coverage['srv/general'] = _cov('cleared');
      // A read that takes a few frames, as the FFI does, still lands first.
      _api.delay = const Duration(milliseconds: 100);
      await _pumpApp(
        tester,
        Builder(
          builder: (context) => TextButton(
            onPressed: () => showExportArchiveDialog(context,
                isDm: false,
                serverId: 'srv',
                channelId: 'general',
                name: 'general',
                messageCount: 3),
            child: const Text('open'),
          ),
        ),
      );
      await tester.tap(find.text('open'));
      // The first frame that shows the dialog already holds the notice.
      for (var i = 0; i < 20 && find.text('Files').evaluate().isEmpty; i++) {
        await tester.pump(const Duration(milliseconds: 16));
      }
      expect(find.text('Files'), findsOneWidget);
      final row = find.descendant(
          of: find.byType(HollowDialog),
          matching: find.byType(HistoryNoticeRow));
      expect(tester.widget<HistoryNoticeRow>(row).text,
          contains('Older messages were cleared here'),
          reason: 'the notice arrived after the dialog had painted');
      await tester.pumpAndSettle();
    });

    testWidgets('a slow read holds the notice\'s place with one line',
        (tester) async {
      _api.coverage['srv/general'] = _cov('cleared');
      _api.delay = const Duration(seconds: 2);
      await _pumpApp(
        tester,
        Builder(
          builder: (context) => TextButton(
            onPressed: () => showExportArchiveDialog(context,
                isDm: false,
                serverId: 'srv',
                channelId: 'general',
                name: 'general',
                messageCount: 3),
            child: const Text('open'),
          ),
        ),
      );
      await tester.tap(find.text('open'));
      await tester.pump(const Duration(milliseconds: 600));
      await tester.pump(const Duration(milliseconds: 300));
      expect(find.text('Export and sign'), findsOneWidget);
      final row = tester.widget<HistoryNoticeRow>(find.byType(HistoryNoticeRow));
      expect(row.text, isNull, reason: 'the place is held while reading');
      await tester.pump(const Duration(seconds: 2));
      await tester.pumpAndSettle();
      expect(find.textContaining('Older messages were cleared here'),
          findsOneWidget);
    });

    testWidgets('a channel held whole shows no notice', (tester) async {
      await _openExport(tester, channelId: 'general');
      expect(_api.asked, ['srv/general']);
      expect(find.textContaining('may be missing'), findsNothing);
    });

    testWidgets('a server export names the channels that begin later',
        (tester) async {
      _api.coverage['srv/general'] = _cov('cleared');
      _api.coverage['srv/memes'] = _cov('joined_later');
      await _openExport(tester, isServer: true, channels: [
        {'channel_id': 'general', 'channel_name': 'general'},
        {'channel_id': 'whole', 'channel_name': 'whole'},
        {'channel_id': 'memes', 'channel_name': 'memes'},
      ]);
      expect(_api.asked, ['srv/general', 'srv/whole', 'srv/memes']);
      expect(find.text(serverExportNoticeText(['general', 'memes'])),
          findsOneWidget);
      expect(find.textContaining('#whole'), findsNothing);
    });

    testWidgets('a DM export reads nothing and says nothing', (tester) async {
      await _openExport(tester, isDm: true);
      expect(_api.asked, isEmpty);
      expect(find.textContaining('may be missing'), findsNothing);
    });

    testWidgets('a phone shows the notice in the same dialog', (tester) async {
      _api.coverage['srv/general'] = _cov('cleared');
      await _openExport(tester,
          channelId: 'general', size: const Size(375, 812));
      expect(find.textContaining('Older messages were cleared here'),
          findsOneWidget);
      expect(tester.takeException(), isNull);
    });
  });

  group('the in-app Archive', () {
    testWidgets('desktop: a channel lacking its start shows the banner',
        (tester) async {
      _api.coverage['srv/general'] = _cov('joined_later');
      await _pumpApp(tester, const ArchiveMessageViewer(),
          overrides: _inApp(), size: const Size(1280, 800));
      expect(
          find.text("This device holds this channel from $_date on. Older "
              "messages haven't all arrived yet, so some may be missing."),
          findsOneWidget);
    });

    testWidgets('the banner never denies a message listed under it',
        (tester) async {
      _api.coverage['srv/general'] = _cov('joined_later');
      final older = ChannelChatMessage(
        senderId: 'alice',
        text: 'older than X',
        timestamp: DateTime.fromMillisecondsSinceEpoch(_fromMs - 3600000),
        messageId: 'm0',
        isMe: false,
      );
      await _pumpApp(tester, const ArchiveMessageViewer(),
          overrides: [
            archiveChannelMessagesProvider
                .overrideWith((ref, key) async => [older, _row('m1')]),
            archiveChannelListProvider.overrideWith((ref) async => const []),
            archiveSelectedChannelProvider.overrideWith((ref) => 'srv:general'),
          ],
          size: const Size(1280, 800));
      expect(find.text('older than X'), findsOneWidget);
      final banner =
          tester.widget<ArchiveHistoryBanner>(find.byType(ArchiveHistoryBanner));
      expect(banner.text, contains('so some may be missing'));
      expect(banner.text, isNot(contains("aren't")));
    });

    testWidgets('the banner is the notice row the export dialog shows',
        (tester) async {
      _api.coverage['srv/general'] = _cov('cleared');
      await _pumpApp(tester, const ArchiveMessageViewer(),
          overrides: _inApp(), size: const Size(1280, 800));
      expect(
          find.descendant(
              of: find.byType(ArchiveHistoryBanner),
              matching: find.byType(HistoryNoticeRow)),
          findsOneWidget);
    });

    testWidgets('desktop: a channel held whole shows none', (tester) async {
      await _pumpApp(tester, const ArchiveMessageViewer(),
          overrides: _inApp(), size: const Size(1280, 800));
      expect(find.byType(ArchiveHistoryBanner), findsNothing);
      expect(find.text('hello m1'), findsOneWidget);
    });

    testWidgets('phone: the same banner', (tester) async {
      _api.coverage['srv/general'] = _cov('cleared', from: null);
      await _pumpApp(
          tester,
          const MobileArchiveViewerRoute(
              serverId: 'srv', channelId: 'general'),
          overrides: _inApp(),
          size: const Size(375, 812));
      expect(
          find.text('Older messages were cleared from this device, so some '
              'may be missing.'),
          findsOneWidget);
      expect(tester.takeException(), isNull);
    });
  });

  group('an imported archive', () {
    final channelArchive = _data(
        _verify(type: 'channel', from: _fromMs, reason: 'joined_later'));
    final serverArchive = _data(_verify(type: 'server', channels: [
      _info('general', from: _fromMs, reason: 'cleared'),
      _info('whole'),
    ]));

    test('a channel archive states it at the top, a server archive per channel',
        () {
      expect(_prep(channelArchive).historyText,
          importedHistoryText(HistoryStatement.fromWire(_fromMs, 'joined_later')!));
      expect(_prep(serverArchive).historyText,
          importedHistoryText(HistoryStatement.fromWire(_fromMs, 'cleared')!),
          reason: 'the first channel is shown first');
      expect(_prep(serverArchive, channel: 'whole').historyText, isNull);
      expect(_prep(_data(_verify(type: 'channel'))).historyText, isNull);
      expect(_prep(_data(_verify(type: 'dm', reason: 'cleared'))).historyText,
          isNull,
          reason: 'a DM archive claims nothing');
    });

    testWidgets('desktop: the viewer shows the archive\'s claim',
        (tester) async {
      await _pumpApp(tester, const ImportedArchivesView(),
          overrides: _imported(channelArchive), size: const Size(1600, 900));
      expect(find.byType(ArchiveHistoryBanner), findsOneWidget);
      expect(find.textContaining('This archive says the device that made it'),
          findsOneWidget);
    });

    testWidgets('desktop: a server archive shows it only for its channel',
        (tester) async {
      await _pumpApp(tester, const ImportedArchivesView(),
          overrides: _imported(serverArchive), size: const Size(1600, 900));
      expect(find.byType(ArchiveHistoryBanner), findsOneWidget);
      await tester.tap(find.text('# whole'));
      await tester.pumpAndSettle();
      expect(find.byType(ArchiveHistoryBanner), findsNothing);
    });

    testWidgets('phone: the viewer shows the archive\'s claim',
        (tester) async {
      await _pumpApp(
          tester,
          const MobileImportedArchiveViewerRoute(path: '/tmp/x.hollow-archive'),
          overrides: _imported(channelArchive),
          size: const Size(375, 812));
      expect(find.textContaining('This archive says the device that made it'),
          findsOneWidget);
      expect(tester.takeException(), isNull);
    });
  });
}
