import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/history_statement.dart';
import 'package:hollow/src/core/providers/storage_provider.dart' show formatBytes;
import 'package:hollow/src/rust/api/archive.dart' as archive_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_chip_tabs.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/archive/shared/archive_history_banner.dart';
import 'package:hollow/src/ui/dialogs/export_to_file.dart';
import 'package:hollow/src/ui/settings/settings_shared.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/ui/components/leaves_with_channel.dart';

/// How long the dialog waits for its history notice before it opens, so it
/// opens at its final size; a slower read holds the notice's place with a line.
const _historyWait = Duration(milliseconds: 500);

/// Show the export archive dialog for a DM, channel, or server.
void showExportArchiveDialog(
  BuildContext context, {
  required bool isDm,
  bool isServer = false,
  String? peerId,
  String? serverId,
  String? channelId,
  String? channelName,
  String? serverName,
  List<Map<String, String>>? channels,
  required String name,
  required int messageCount,
}) {
  final notice = isDm || serverId == null
      ? null
      : _HistoryNotice(exportHistoryNotice(
          serverId: serverId,
          isServer: isServer,
          channelId: channelId,
          channels: channels ?? const [],
        ));
  _openWhenRead(
    context,
    notice,
    () => LeavesWithChannel.over(
      isDm || channelId == null ? null : '$serverId:$channelId',
      _ExportArchiveDialogContent(
        isDm: isDm,
        isServer: isServer,
        peerId: peerId,
        serverId: serverId,
        channelId: channelId,
        channelName: channelName,
        serverName: serverName,
        channels: channels,
        name: name,
        messageCount: messageCount,
        notice: notice,
      ),
    ),
  ).catchError((_) {});
}

Future<void> _openWhenRead(BuildContext context, _HistoryNotice? notice,
    Widget Function() dialog) async {
  if (notice != null && !notice.answered) {
    final waited = Completer<void>();
    final timer = Timer(_historyWait, waited.complete);
    await Future.any([notice.done, waited.future]);
    timer.cancel();
  }
  if (!context.mounted) return;
  showHollowDialog(context: context, builder: (_) => dialog());
}

/// What an export will say about where history begins, null when every
/// exported channel is known to begin at its start. A channel whose read fails
/// counts as one that may be missing older messages, never as whole, and never
/// hides the channels already read.
Future<String?> exportHistoryNotice({
  required String serverId,
  required bool isServer,
  required String? channelId,
  required List<Map<String, String>> channels,
}) async {
  Future<HistoryStatement?> read(String cid) async {
    try {
      final c = await storage_api.channelHistoryCoverage(
          serverId: serverId, channelId: cid);
      return c == null
          ? null
          : HistoryStatement.fromWire(c.historyFrom?.toInt(), c.historyReason);
    } catch (_) {
      return const HistoryStatement(from: null, reason: HistoryReason.other);
    }
  }

  if (isServer) {
    final listed = [
      for (final ch in channels)
        if (ch['channel_id'] case final cid?) (cid, ch['channel_name'] ?? cid),
    ];
    final statements = await Future.wait([for (final (cid, _) in listed) read(cid)]);
    final partial = [
      for (var i = 0; i < listed.length; i++)
        if (statements[i] != null) listed[i].$2,
    ];
    return partial.isEmpty ? null : serverExportNoticeText(partial);
  }
  if (channelId == null) return null;
  try {
    final c = await storage_api.channelHistoryCoverage(
        serverId: serverId, channelId: channelId);
    final s = c == null
        ? null
        : HistoryStatement.fromWire(c.historyFrom?.toInt(), c.historyReason);
    return s == null ? null : channelExportNoticeText(s);
  } catch (_) {
    return channelExportUnknownText;
  }
}

/// The notice read, started before the dialog opens.
class _HistoryNotice {
  _HistoryNotice(Future<String?> read) {
    done = read.then((t) {
      text = t;
      answered = true;
    }, onError: (Object _) {
      text = channelExportUnknownText;
      answered = true;
    });
  }

  late final Future<void> done;
  bool answered = false;
  String? text;
}

class _ExportArchiveDialogContent extends StatefulWidget {
  final bool isDm;
  final bool isServer;
  final String? peerId;
  final String? serverId;
  final String? channelId;
  final String? channelName;
  final String? serverName;
  final List<Map<String, String>>? channels;
  final String name;
  final int messageCount;
  final _HistoryNotice? notice;

  const _ExportArchiveDialogContent({
    required this.isDm,
    this.isServer = false,
    this.peerId,
    this.serverId,
    this.channelId,
    this.channelName,
    this.serverName,
    this.channels,
    required this.name,
    required this.messageCount,
    this.notice,
  });

  @override
  State<_ExportArchiveDialogContent> createState() =>
      _ExportArchiveDialogContentState();
}

class _ExportArchiveDialogContentState
    extends State<_ExportArchiveDialogContent> with HollowDialogAction {
  String _fileMode = 'full';

  @override
  void initState() {
    super.initState();
    final notice = widget.notice;
    if (notice != null && !notice.answered) {
      notice.done.then((_) {
        if (mounted) setState(() {});
      });
    }
  }

  Future<BigInt> _write(String outputPath) {
    if (widget.isServer) {
      return archive_api.exportServerArchive(
        serverId: widget.serverId!,
        serverName: widget.serverName ?? widget.name,
        channelsJson: jsonEncode(widget.channels ?? []),
        outputPath: outputPath,
        fileMode: _fileMode,
      );
    }
    if (widget.isDm) {
      return archive_api.exportDmArchive(
        peerId: widget.peerId!,
        outputPath: outputPath,
        fileMode: _fileMode,
      );
    }
    return archive_api.exportChannelArchive(
      serverId: widget.serverId!,
      channelId: widget.channelId!,
      channelName: widget.channelName,
      outputPath: outputPath,
      fileMode: _fileMode,
    );
  }

  Future<void> _export() async {
    int? size;
    final ok = await runDialogAction(
      () async => size = await exportToFile(
        container: ProviderScope.containerOf(context, listen: false),
        fileName: '${exportFileStem(widget.name)}.hollow-archive',
        extension: 'hollow-archive',
        pickerTitle: 'Save archive',
        write: _write,
      ),
      fallback: "Couldn't export the archive. Try again.",
    );
    if (!ok || !mounted) return;
    if (size == null) {
      // The picker was cancelled: nothing happened, so nothing to say.
      setState(() => actionRunning = false);
      return;
    }
    Navigator.of(context).pop();
    HollowToast.show(context, 'Archive exported (${formatBytes(size!)})',
        type: HollowToastType.success);
  }

  static const _fileModes = <(String, String, String)>[
    ('full', 'Full', 'Includes every file up to 34 MB. The largest archive.'),
    ('images_only', 'Images only',
        'Includes images, and leaves out videos and large files.'),
    ('placeholder', 'Messages only',
        "Keeps each file's name, not the file. The smallest archive."),
  ];

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final modeDescription =
        _fileModes.firstWhere((m) => m.$1 == _fileMode).$3;
    final count = widget.messageCount;
    final notice = widget.notice;

    return HollowDialog(
      title: 'Export ${widget.name}',
      width: 420,
      busy: actionRunning,
      error: actionError,
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          HollowDialogText(count > 0
              ? 'Saves ${_countLabel(count)} to one file. The archive is '
                  'signed, so anyone can check it came from you.'
              : 'Saves this conversation to one file. The archive is signed, '
                  'so anyone can check it came from you.'),
          if (notice != null && (!notice.answered || notice.text != null)) ...[
            const SizedBox(height: HollowSpacing.md),
            HistoryNoticeRow(text: notice.text),
          ],
          if (widget.isServer) _LeftOutLine(serverId: widget.serverId!),
          const SizedBox(height: HollowSpacing.lg),
          const SettingsFieldLabel(label: 'Files'),
          const SizedBox(height: HollowSpacing.sm),
          // Stacks on a narrow phone rather than cut the labels short.
          HollowChipTabs<String>(
            expand: true,
            selected: _fileMode,
            onSelected: (mode) {
              if (!actionRunning) setState(() => _fileMode = mode);
            },
            tabs: [
              for (final (mode, label, _) in _fileModes)
                HollowChipTab(value: mode, label: label),
            ],
          ),
          const SizedBox(height: HollowSpacing.sm),
          Text(
            modeDescription,
            style: HollowTypography.bodySmall.copyWith(
              color: hollow.textSecondary,
            ),
          ),
        ],
      ),
      actions: [
        HollowButton.ghost(
          onPressed: actionRunning ? null : () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        HollowButton.filled(
          onPressed: _export,
          loading: actionRunning,
          child: const Text('Export and sign'),
        ),
      ],
    );
  }
}

/// "1 message", "1,204 messages".
String _countLabel(int count) {
  final digits = count.toString();
  final grouped = digits.replaceAllMapped(
      RegExp(r'\B(?=(\d{3})+(?!\d))'), (_) => ',');
  return '$grouped ${count == 1 ? 'message' : 'messages'}';
}

/// That a server's export has no NSFW channels this device hides; nothing where
/// the device may not say so.
class _LeftOutLine extends ConsumerWidget {
  final String serverId;
  const _LeftOutLine({required this.serverId});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final count = hiddenChannelCount(
        ref.watch(ageGateProvider),
        ref.watch(serverChannelsProvider(serverId)).valueOrNull ?? const {},
        ownRoom: ref.watch(ownVoiceRoomProvider(serverId)));
    if (count == 0) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.only(top: HollowSpacing.md),
      child: HollowDialogText(count == 1
          ? "This device hides 1 NSFW channel, so it isn't in the archive."
          : "This device hides $count NSFW channels, so they aren't in the "
              'archive.'),
    );
  }
}
