import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/archive_provider.dart';
import 'package:hollow/src/rust/api/archive.dart' as archive_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/archive/archive_message_viewer.dart';
import 'package:hollow/src/ui/archive/imported_archives_view.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/dialogs/export_archive_dialog.dart';
import 'package:hollow/src/ui/mobile/mobile_archive_viewer_route.dart';
import 'package:hollow/src/ui/mobile/mobile_imported_archive_viewer_route.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/storage_settings_cards.dart';

import '../helpers/test_app.dart';

/// Where a channel's history begins, as the export dialog, the Archive viewers
/// and an empty channel show it, at desktop (1280x800) and phone (390x844)
/// sizes in dark and light. The export dialog and the in-app banner also land
/// as one before|after image: the same widget without a statement, then with.
/// Output: HOLLOW_SHOT_DIR, else build/ui_screenshots/archive_history.
class _Api implements RustLibApi {
  final coverage = <String, storage_api.ChannelHistoryCoverage>{};
  final checks = <String, storage_api.HistoryCheck>{};
  int? window;
  Duration? delay;

  @override
  Future<storage_api.HistoryCheck?> crateApiStorageChannelHistoryCheck({
    required String serverId,
    required String channelId,
  }) async =>
      checks['$serverId/$channelId'];

  @override
  Future<int?> crateApiStorageHistoryWindow() async => window;

  @override
  Future<storage_api.HistoryWindowChange> crateApiStorageSetHistoryWindow({int? days}) async {
    window = days;
    return const storage_api.HistoryWindowChange(narrowed: true, widened: false);
  }

  @override
  Future<storage_api.ChannelHistoryCoverage?>
      crateApiStorageChannelHistoryCoverage({
    required String serverId,
    required String channelId,
  }) async {
    if (delay case final d?) await Future<void>.delayed(d);
    return coverage['$serverId/$channelId'];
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

/// Oct 19, 2026 at noon UTC.
const _fromMs = 1792411200000;

const _texts = [
  'Did anyone save the notes from the last meetup?',
  'I have them, posting the summary tonight.',
  'Thanks! The part about the venue was the bit I missed.',
  'Same venue as before, doors at seven.',
];

List<ChannelChatMessage> _rows() => [
      for (var i = 0; i < _texts.length; i++)
        ChannelChatMessage(
          senderId: i.isEven ? 'alice' : 'bob',
          text: _texts[i],
          timestamp:
              DateTime.fromMillisecondsSinceEpoch(_fromMs + 3600000 * (i + 1)),
          messageId: 'm$i',
          isMe: false,
        ),
    ];

archive_api.ArchiveData _archive({int? from, String? reason}) {
  final v = archive_api.ArchiveVerifyResult(
    archiveType: 'channel',
    exporterPeerId: '12D3KooWexporter',
    exportTimestamp: _fromMs + 86400000 * 30,
    messageCount: _texts.length,
    archiveSignatureValid: true,
    messagesWithValidSig: _texts.length,
    messagesWithInvalidSig: 0,
    messagesWithoutSig: 0,
    participantIds: const ['alice', 'bob'],
    serverId: 'srv',
    channelId: 'general',
    channelName: 'general',
    channels: const [],
    historyFrom: from,
    historyReason: reason,
  );
  return archive_api.ArchiveData(
    archiveType: 'channel',
    exporterPeerId: v.exporterPeerId,
    exportTimestamp: v.exportTimestamp,
    fileMode: 'placeholder',
    serverId: 'srv',
    channelId: 'general',
    channelName: 'general',
    channels: const [],
    participants: const ['alice', 'bob'],
    messages: [
      for (var i = 0; i < _texts.length; i++)
        archive_api.ArchiveMessageFfi(
          messageId: 'm$i',
          senderId: i.isEven ? 'alice' : 'bob',
          text: _texts[i],
          timestamp: _fromMs + 3600000 * (i + 1),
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

List<Override> _inApp(String channel) => [
      archiveChannelMessagesProvider.overrideWith((ref, key) async => _rows()),
      archiveChannelListProvider.overrideWith((ref) async => const []),
      archiveSelectedChannelProvider.overrideWith((ref) => 'srv:$channel'),
    ];

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${sep}build${sep}ui_screenshots${sep}archive_history';

  setUpAll(() async {
    RustLib.initMock(api: _api);
    final lucide =
        await rootBundle.load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    final families = <String, List<ByteData>>{};
    for (final face in Directory('assets/fonts').listSync()) {
      final name = face.uri.pathSegments.last;
      if (!name.endsWith('.ttf')) continue;
      final family = name.startsWith('Onest')
          ? 'Onest'
          : name.startsWith('GeistMono')
              ? 'GeistMono'
              : null;
      if (family == null) continue;
      families
          .putIfAbsent(family, () => [])
          .add(ByteData.view(File(face.path).readAsBytesSync().buffer));
    }
    for (final e in families.entries) {
      final loader = FontLoader(e.key);
      for (final b in e.value) {
        loader.addFont(Future.value(b));
      }
      await loader.load();
    }
  });
  setUp(() {
    _api.delay = null;
    _api.window = null;
    _api.checks
      ..clear()
      // From the oldest row's day, then from three days later.
      ..['srv/whole'] = const storage_api.HistoryCheck(from: _fromMs, at: _fromMs + 30 * 86400000)
      ..['srv/later'] = const storage_api.HistoryCheck(from: _fromMs + 3 * 86400000, at: _fromMs + 30 * 86400000);
    _api.coverage
      ..clear()
      ..['srv/general'] = const storage_api.ChannelHistoryCoverage(
          historyFrom: _fromMs, historyReason: 'cleared')
      ..['srv/later'] = const storage_api.ChannelHistoryCoverage(
          historyFrom: _fromMs, historyReason: 'joined_later');
  });

  Future<Uint8List> grab(WidgetTester tester) async {
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    late Uint8List bytes;
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      bytes = data!.buffer.asUint8List();
    });
    return bytes;
  }

  Future<void> save(WidgetTester tester, String name, Uint8List bytes) async {
    await tester.runAsync(() async {
      final file = File('$outDir$sep$name.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(bytes);
      debugPrint('[screenshot] wrote ${file.path}');
    });
  }

  /// Puts [before] and [after] side by side, 16 px apart, as one PNG.
  Future<void> pair(WidgetTester tester, String name, Uint8List before,
      Uint8List after) async {
    late Uint8List out;
    await tester.runAsync(() async {
      Future<ui.Image> decode(Uint8List b) async =>
          (await (await ui.instantiateImageCodec(b)).getNextFrame()).image;
      final l = await decode(before);
      final r = await decode(after);
      const gap = 16.0;
      final w = l.width + gap + r.width;
      final h = l.height > r.height ? l.height : r.height;
      final rec = ui.PictureRecorder();
      final canvas = Canvas(rec);
      canvas.drawRect(Rect.fromLTWH(0, 0, w, h.toDouble()),
          Paint()..color = const Color(0xFF808080)); // design-ignore: test seam
      canvas.drawImage(l, Offset.zero, Paint());
      canvas.drawImage(r, Offset(l.width + gap, 0), Paint());
      final img = await rec.endRecording().toImage(w.toInt(), h);
      out = (await img.toByteData(format: ui.ImageByteFormat.png))!
          .buffer
          .asUint8List();
    });
    await save(tester, name, out);
  }

  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 6; i++) {
      await tester.pump(const Duration(milliseconds: 100));
    }
  }

  /// One labelled pane of [size] showing [pane].
  Future<void> mount(
    WidgetTester tester, {
    required Widget pane,
    required String label,
    required Size size,
    List<Override> overrides = const [],
    bool light = false,
    double scale = 1.0,
  }) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    // A fresh tree per pane: a reused app would keep the last dialog and scope.
    await tester.pumpWidget(const SizedBox());
    await tester.pumpWidget(RepaintBoundary(
      key: shotKey,
      child: ProviderScope(
        overrides: hollowTestOverrides(extra: overrides),
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          builder: (context, child) => MediaQuery(
            data: MediaQuery.of(context)
                .copyWith(textScaler: TextScaler.linear(scale)),
            child: child!,
          ),
          home: Scaffold(
            body: Builder(builder: (context) {
              final hollow = HollowTheme.of(context);
              return ColoredBox(
                color: hollow.background,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    ColoredBox(
                      color: hollow.surface,
                      child: Padding(
                        padding: const EdgeInsets.all(HollowSpacing.sm),
                        child: MediaQuery.withNoTextScaling(
                          child: Text(label,
                              style: HollowTypography.caption
                                  .copyWith(color: hollow.textSecondary)),
                        ),
                      ),
                    ),
                    Expanded(child: pane),
                  ],
                ),
              );
            }),
          ),
        ),
      ),
    ));
    await settle(tester);
  }

  Widget opener({String channel = 'general', bool server = false}) =>
      Builder(
        builder: (context) => Center(
          child: HollowButton(
            child: const Text('open'),
            onPressed: () => showExportArchiveDialog(
              context,
              isDm: false,
              isServer: server,
              serverId: 'srv',
              channelId: server ? null : channel,
              channelName: server ? null : channel,
              serverName: 'Book club',
              channels: server
                  ? const [
                      {'channel_id': 'general', 'channel_name': 'general'},
                      {'channel_id': 'whole', 'channel_name': 'events'},
                      {'channel_id': 'later', 'channel_name': 'off-topic'},
                    ]
                  : null,
              name: server ? 'Book club' : channel,
              messageCount: 214,
            ),
          ),
        ),
      );

  Future<Uint8List> exportShot(WidgetTester tester,
      {required String label,
      required Size size,
      String channel = 'general',
      bool server = false,
      bool light = false,
      double scale = 1.0}) async {
    await mount(tester,
        pane: opener(channel: channel, server: server),
        label: label,
        size: size,
        light: light,
        scale: scale);
    await tester.tap(find.text('open'));
    await settle(tester);
    return grab(tester);
  }

  const desktop = Size(1280, 800);
  const phone = Size(390, 844);

  for (final light in [false, true]) {
    final theme = light ? 'light' : 'dark';

    testWidgets('export dialog before|after desktop $theme', (tester) async {
      final before = await exportShot(tester,
          label: 'Before: a channel held whole (no statement)',
          size: desktop,
          channel: 'whole',
          light: light);
      final after = await exportShot(tester,
          label: 'After: a channel cleared on this device',
          size: desktop,
          light: light);
      await pair(tester, 'cmp_export_desktop_$theme', before, after);
    });

    testWidgets('export dialog before|after phone $theme', (tester) async {
      final before = await exportShot(tester,
          label: 'Before', size: phone, channel: 'whole', light: light);
      final after = await exportShot(tester,
          label: 'After: cleared', size: phone, light: light);
      await pair(tester, 'cmp_export_phone_$theme', before, after);
    });

    testWidgets('server export notice desktop $theme', (tester) async {
      final shot = await exportShot(tester,
          label: 'After: server export, two channels begin later',
          size: desktop,
          server: true,
          light: light);
      await save(tester, 'export_server_desktop_$theme', shot);
    });

    testWidgets('in-app banner before|after desktop $theme', (tester) async {
      await mount(tester,
          pane: const ArchiveMessageViewer(),
          label: 'Before: a channel held whole (no statement)',
          size: desktop,
          overrides: _inApp('whole'),
          light: light);
      final before = await grab(tester);
      await mount(tester,
          pane: const ArchiveMessageViewer(),
          label: 'After: a channel this device joined later',
          size: desktop,
          overrides: _inApp('later'),
          light: light);
      final after = await grab(tester);
      await pair(tester, 'cmp_inapp_desktop_$theme', before, after);
    });

    testWidgets('in-app banner before|after phone $theme', (tester) async {
      await mount(tester,
          pane: const MobileArchiveViewerRoute(
              serverId: 'srv', channelId: 'whole'),
          label: 'Before',
          size: phone,
          overrides: _inApp('whole'),
          light: light);
      final before = await grab(tester);
      await mount(tester,
          pane: const MobileArchiveViewerRoute(
              serverId: 'srv', channelId: 'general'),
          label: 'After: cleared',
          size: phone,
          overrides: _inApp('general'),
          light: light);
      final after = await grab(tester);
      await pair(tester, 'cmp_inapp_phone_$theme', before, after);
    });

    testWidgets('imported archive banner desktop $theme', (tester) async {
      await mount(tester,
          pane: const ImportedArchivesView(),
          label: 'After: an imported archive states where it begins',
          size: desktop,
          overrides: _imported(
              _archive(from: _fromMs, reason: 'joined_later')),
          light: light);
      await save(tester, 'imported_desktop_$theme', await grab(tester));
    });

    testWidgets('imported archive banner phone $theme', (tester) async {
      await mount(tester,
          pane: const MobileImportedArchiveViewerRoute(
              path: '/tmp/x.hollow-archive'),
          label: 'After: imported',
          size: phone,
          overrides: _imported(_archive(from: _fromMs, reason: 'cleared')),
          light: light);
      await save(tester, 'imported_phone_$theme', await grab(tester));
    });

    for (final (name, channel) in [
      ('whole', 'whole'),
      ('cleared', 'general'),
      ('joined_later', 'later'),
    ]) {
      for (final (form, size) in [('desktop', desktop), ('phone', phone)]) {
        testWidgets('empty state $name $form $theme', (tester) async {
          // The cleared and joined-later lines carry no date in the empty state.
          _api.coverage.updateAll((k, c) => storage_api.ChannelHistoryCoverage(
              historyReason: c.historyReason));
          await mount(tester,
              pane: channelConversationStart('general',
                  serverId: 'srv', channelId: channel),
              label: 'Empty channel: $name',
              size: size,
              light: light);
          await save(
              tester, 'empty_${name}_${form}_$theme', await grab(tester));
        });
      }
    }
  }

  // A read slower than the dialog waits for holds the notice's place.
  for (final light in [false, true]) {
    final theme = light ? 'light' : 'dark';
    testWidgets('export dialog while the notice reads $theme', (tester) async {
      _api.delay = const Duration(seconds: 3);
      await mount(tester,
          pane: opener(),
          label: 'A slow read: the notice keeps its place',
          size: desktop,
          light: light);
      await tester.tap(find.text('open'));
      await settle(tester);
      await settle(tester);
      await save(tester, 'export_reading_desktop_$theme', await grab(tester));
      await tester.pump(const Duration(seconds: 3));
      await settle(tester);
    });
  }

  // T4 and the check line.
  for (final light in [false, true]) {
    final theme = light ? 'light' : 'dark';
    Widget card() => const SingleChildScrollView(child: SettingsPage(title: 'Files & storage', children: [StorageHistorySection()]));

    testWidgets('check line before|after desktop $theme', (tester) async {
      _api.checks.remove('srv/general');
      await mount(tester,
          pane: const ArchiveMessageViewer(),
          label: 'Before: a channel held whole, never checked',
          size: desktop,
          overrides: _inApp('whole2'),
          light: light);
      final before = await grab(tester);
      await mount(tester,
          pane: const ArchiveMessageViewer(),
          label: 'After: checked against one member',
          size: desktop,
          overrides: _inApp('whole'),
          light: light);
      final after = await grab(tester);
      await pair(tester, 'cmp_check_desktop_$theme', before, after);
    });

    testWidgets('check line with a later start phone $theme', (tester) async {
      await mount(tester,
          pane: const MobileArchiveViewerRoute(serverId: 'srv', channelId: 'later'),
          label: 'After: joined later, checked from a later day',
          size: phone,
          overrides: _inApp('later'),
          light: light);
      await save(tester, 'check_later_phone_$theme', await grab(tester));
    });

    testWidgets('message history card desktop $theme', (tester) async {
      await mount(tester, pane: card(), label: 'Before: keep everything', size: desktop, light: light);
      final before = await grab(tester);
      _api.window = 30;
      await mount(tester, pane: card(), label: 'After: the last 30 days', size: desktop, light: light);
      final after = await grab(tester);
      await pair(tester, 'cmp_history_card_desktop_$theme', before, after);
    });

    testWidgets('message history card and confirm phone $theme', (tester) async {
      _api.window = 90;
      await mount(tester, pane: SettingsDensity(touch: true, child: card()), label: 'The last 90 days', size: phone, light: light);
      await save(tester, 'history_card_phone_$theme', await grab(tester));
      await tester.tap(find.text('1 week'));
      await settle(tester);
      await save(tester, 'history_confirm_phone_$theme', await grab(tester));
    });

    testWidgets('message history confirm desktop $theme', (tester) async {
      await mount(tester, pane: card(), label: 'Narrowing asks first', size: desktop, light: light);
      await tester.tap(find.text('30 days'));
      await settle(tester);
      await save(tester, 'history_confirm_desktop_$theme', await grab(tester));
    });
  }

  // Fit at the narrowest phone and twice the text size.
  testWidgets('export dialog 320 x2', (tester) async {
    final shot = await exportShot(tester,
        label: 'After: 320 px, text x2',
        size: const Size(320, 900),
        scale: 2.0);
    await save(tester, 'export_320_x2', shot);
  });
  testWidgets('in-app banner phone 320 x2', (tester) async {
    await mount(tester,
        pane: const MobileArchiveViewerRoute(
            serverId: 'srv', channelId: 'later'),
        label: 'After: 320 px, text x2',
        size: const Size(320, 900),
        overrides: _inApp('later'),
        scale: 2.0);
    await save(tester, 'inapp_320_x2', await grab(tester));
  });
}
