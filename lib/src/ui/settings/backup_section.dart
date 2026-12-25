import 'dart:io';

import 'package:flutter/material.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_shared.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/services/attachment_export.dart';

/// Kept for the legacy settings dialog, which still names it.
typedef BackupCategoryView = BackupFileRow;

/// The shortest export passphrase; Rust's `export_backup` holds the same floor.
/// The file carries the master key and the whole history, open to an offline
/// search, and a few words clear twelve characters easily.
const int kMinBackupPassphraseChars = 12;

/// The "Backup file" row: exports the identity, friends, servers and messages
/// to one encrypted file.
class BackupFileRow extends StatefulWidget {
  const BackupFileRow({super.key});
  @override
  State<BackupFileRow> createState() => _BackupFileRowState();
}

class _BackupFileRowState extends State<BackupFileRow> {
  // Holds the button in its loading state while exportBackup runs, which
  // encrypts the identity, the messages and optionally the files and takes
  // seconds.
  bool _exporting = false;

  Future<void> _exportBackup() async {
    if (_exporting) return;
    final options = await showHollowDialog<_BackupOptions>(
      context: context,
      builder: (ctx) => const _ExportBackupDialog(),
    );
    if (options == null || !mounted) return;
    final container = ProviderScope.containerOf(context, listen: false);
    if (Platform.isAndroid || Platform.isIOS) {
      return _exportOnPhone(container, options);
    }

    final result = await pickSavePathFor(container, 'hollow-backup.hollow',
        dialogTitle: 'Export backup', allowedExtensions: ['hollow']);
    if (result == null || !mounted) return;

    setState(() => _exporting = true);
    final keptOut = _keptFilesStayOut(container, options);
    try {
      final size = await storage_api.exportBackup(
        outputPath: result,
        includeVault: options.includeVault && !keptOut,
        includeFiles: options.includeFiles,
        passphrase: options.passphrase,
      );
      if (!mounted) return;
      _showExported(size, keptOut || _keptFilesStayOut(container, options));
    } catch (e) {
      if (!mounted) return;
      HollowToast.show(
          context,
          friendlyError(e,
              fallback: "Couldn't export the backup. Try again."),
          type: HollowToastType.error);
    } finally {
      if (mounted) setState(() => _exporting = false);
    }
  }

  /// Whether the files the person asked for stay out for their size. Asked
  /// again after the export: the size may have come in only then.
  static bool _keptFilesStayOut(
          ProviderContainer container, _BackupOptions options) =>
      options.includeVault &&
      keptFilesPast(container.read(storageBreakdownProvider).valueOrNull,
              kBackupVaultLimitMb) !=
          null;

  void _showExported(BigInt bytes, bool keptOut) {
    final mb = (bytes.toDouble() / (1024 * 1024)).toStringAsFixed(1);
    HollowToast.show(
        context,
        keptOut
            ? 'Backup exported without the files you keep for your servers '
                '($mb MB)'
            : 'Backup exported ($mb MB)',
        type: HollowToastType.success);
  }

  /// Rust writes to a path it owns, so the backup is staged in the data root
  /// and handed to the phone's save sheet from there, a piece at a time.
  /// Nothing is written or opened while the app lock covers the app.
  Future<void> _exportOnPhone(
      ProviderContainer container, _BackupOptions options) async {
    if (await coveredByLock(container) || !mounted) return;
    setState(() => _exporting = true);
    final tmpPath = '$hollowDataDir/hollow-backup-export.hollow';
    final keptOut = _keptFilesStayOut(container, options);
    try {
      final written = await storage_api.exportBackup(
        outputPath: tmpPath,
        includeVault: options.includeVault && !keptOut,
        includeFiles: options.includeFiles,
        passphrase: options.passphrase,
      );
      final savePath =
          await saveFileFromPhone(container, 'hollow-backup.hollow', tmpPath);
      await _removeStaged(tmpPath);
      if (!mounted || savePath == null) return;
      _showExported(written, keptOut || _keptFilesStayOut(container, options));
    } catch (e) {
      await _removeStaged(tmpPath);
      if (!mounted) return;
      HollowToast.show(
          context,
          friendlyError(e,
              fallback: "Couldn't export the backup. Try again."),
          type: HollowToastType.error);
    } finally {
      if (mounted) setState(() => _exporting = false);
    }
  }

  /// Through AtRest, so the file key row dies with the staged copy.
  static Future<void> _removeStaged(String path) async {
    try {
      await AtRest.remove(path);
    } catch (_) {}
  }

  @override
  Widget build(BuildContext context) {
    return SettingsRow(
      title: 'Backup file',
      subtitle:
          'Your identity, friends, servers and messages in one encrypted file',
      trailing: HollowButton.outline(
        compact: true,
        onPressed: _exporting ? null : _exportBackup,
        loading: _exporting,
        child: const Text('Export'),
      ),
    );
  }
}

class _BackupOptions {
  final String passphrase;
  final bool includeFiles;
  final bool includeVault;

  const _BackupOptions(this.passphrase, this.includeFiles, this.includeVault);
}

class _ExportBackupDialog extends ConsumerStatefulWidget {
  const _ExportBackupDialog();

  @override
  ConsumerState<_ExportBackupDialog> createState() => _ExportBackupDialogState();
}

class _ExportBackupDialogState extends ConsumerState<_ExportBackupDialog> {
  final _passphrase = TextEditingController();
  final _repeat = TextEditingController();
  bool _includeFiles = false;
  bool _includeVault = false;
  String? _passError;
  String? _error;

  @override
  void dispose() {
    _passphrase.dispose();
    _repeat.dispose();
    super.dispose();
  }

  bool get _filled =>
      _passphrase.text.trim().isNotEmpty && _repeat.text.trim().isNotEmpty;

  void _submit() {
    if (!_filled) return;
    final pass = _passphrase.text.trim();
    if (pass.runes.length < kMinBackupPassphraseChars) {
      setState(() => _passError =
          'Use at least $kMinBackupPassphraseChars characters. A few words work well.');
      return;
    }
    if (pass != _repeat.text.trim()) {
      setState(() => _error = "The passphrases don't match.");
      return;
    }
    Navigator.of(context).pop(_BackupOptions(pass, _includeFiles, _includeVault));
  }

  void _changed() => setState(() {
        _passError = null;
        _error = null;
      });

  @override
  Widget build(BuildContext context) {
    final kept = _includeVault
        ? keptFilesPast(ref.watch(storageBreakdownProvider).valueOrNull,
            kBackupVaultLimitMb)
        : null;
    return HollowDialog(
      title: 'Export a backup',
      width: 420,
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          const HollowDialogText(
            'The file is encrypted with a passphrase you choose, at least '
            '$kMinBackupPassphraseChars characters. You need it to restore '
            'the backup.',
          ),
          const SizedBox(height: HollowSpacing.lg),
          const SettingsFieldLabel(label: 'Passphrase'),
          const SizedBox(height: HollowSpacing.xs),
          HollowTextField(
            controller: _passphrase,
            obscureText: true,
            autofocus: true,
            errorText: _passError,
            onChanged: (_) => _changed(),
            onSubmitted: (_) => FocusScope.of(context).nextFocus(),
          ),
          const SizedBox(height: HollowSpacing.md),
          const SettingsFieldLabel(label: 'Repeat the passphrase'),
          const SizedBox(height: HollowSpacing.xs),
          HollowTextField(
            controller: _repeat,
            obscureText: true,
            errorText: _error,
            onChanged: (_) => _changed(),
            onSubmitted: (_) => _submit(),
          ),
          const SizedBox(height: HollowSpacing.md),
          SettingsSwitchRow(
            title: 'Include downloaded files',
            value: _includeFiles,
            onChanged: (v) => setState(() => _includeFiles = v),
          ),
          SettingsSwitchRow(
            title: 'Include files you keep for your servers',
            subtitle: kept == null
                ? null
                : 'The files you keep for your servers take '
                    '${formatBytes(kept)}. A backup holds up to '
                    '$kBackupVaultLimitMb MB of them, so this one leaves them '
                    'out.',
            value: _includeVault,
            onChanged: (v) => setState(() => _includeVault = v),
          ),
        ],
      ),
      actions: [
        HollowButton.ghost(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        HollowButton.filled(
          onPressed: _filled ? _submit : null,
          child: const Text('Export'),
        ),
      ],
    );
  }
}
