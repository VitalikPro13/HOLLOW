import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/saved_messages_provider.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';

/// What quitting or restarting now would cost a file on its way to our
/// storage node (A-S7-8): a title and a body, or nothing.
@immutable
class StorageExitWarning {
  final String title;
  final String body;
  const StorageExitWarning(this.title, this.body);

  @override
  bool operator ==(Object other) =>
      other is StorageExitWarning && other.title == title && other.body == body;

  @override
  int get hashCode => Object.hash(title, body);

  @override
  String toString() => 'StorageExitWarning($title | $body)';
}

/// The warning for [busy], null when nothing would be lost. A large send still
/// in its pass starts over at the next start, or is lost when too many of its
/// passes were cut short, so it speaks first; a node-only post only waits, and
/// names who waits for it ([ownMaster] = Saved messages). One whose file is
/// ready and only waits for the connection starts over as well.
StorageExitWarning? storageExitWarning(
  node_api.BusyFfi busy, {
  required bool restart,
  required String? ownMaster,
  required String Function(String master) nameOf,
}) {
  if (busy.sealing > 0) {
    return StorageExitWarning(
      'Hollow is still preparing a file to send',
      switch ((lost: busy.sealingLastTry > 0, restart: restart)) {
        (lost: true, restart: true) => "If you restart now, it won't be sent.",
        (lost: true, restart: false) => "If you quit now, it won't be sent.",
        (lost: false, restart: true) =>
          'If you restart now, this starts over afterwards.',
        (lost: false, restart: false) =>
          'If you quit now, this starts over the next time you open Hollow.',
      },
    );
  }
  if (busy.waiting > 0) {
    return StorageExitWarning(
      'A file is still waiting to be sent',
      restart
          ? 'If you restart now, Hollow prepares the file again afterwards.'
          : 'If you quit now, Hollow prepares the file again the next time you '
              'open it.',
    );
  }
  if (busy.nodeOnlyCopying > 0) {
    final peer = busy.firstPeer;
    final String body;
    if (peer != null && peer.isNotEmpty && peer == ownMaster) {
      body = "Your other devices can't get it until the copy is done.";
    } else if (peer != null && peer.isNotEmpty) {
      body = "${nameOf(peer)} can't get it until the copy is done.";
    } else {
      body = "It can't be downloaded until the copy is done.";
    }
    return StorageExitWarning(
        'Hollow is still copying a file to your storage node', body);
  }
  return null;
}

/// Asks before Hollow quits ([restart] false) or restarts for an update while
/// a file is still on its way to our storage node. True = go ahead.
///
/// It only ever asks: nothing waits on Rust beyond one sync read, an error
/// there or no screen to ask on goes ahead, and the anyway button is always
/// there.
Future<bool> confirmExitWhileStorageBusy(
  BuildContext? context, {
  required bool restart,
}) async {
  if (context == null || !context.mounted) return true;
  final node_api.BusyFfi busy;
  try {
    busy = node_api.storageNodeBusy();
  } catch (_) {
    return true;
  }
  final read = ProviderScope.containerOf(context, listen: false).read;
  // Nothing routes above the lock cover.
  if (read(appLockedProvider)) return true;
  final warning = storageExitWarning(
    busy,
    restart: restart,
    ownMaster: read(savedMessagesPeerIdProvider),
    nameOf: (m) => displayNameFor(read(profileProvider), m),
  );
  if (warning == null || !context.mounted) return true;
  final go = await showHollowDialog<bool>(
    context: context,
    builder: (ctx) => HollowDialog(
      title: warning.title,
      width: 420,
      content: HollowDialogText(warning.body),
      actions: [
        HollowButton.ghost(
          onPressed: () => Navigator.of(ctx).pop(false),
          child: const Text('Keep Hollow open'),
        ),
        HollowButton.filled(
          onPressed: () => Navigator.of(ctx).pop(true),
          child: Text(restart ? 'Restart anyway' : 'Quit anyway'),
        ),
      ],
    ),
  );
  return go ?? false;
}
