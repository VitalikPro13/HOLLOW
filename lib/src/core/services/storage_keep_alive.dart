import 'dart:io' show Platform;

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../rust/api/storage_node.dart' as node_api;
import '../providers/file_transfer_provider.dart';
import '../providers/os_call_provider.dart';
import '../providers/storage_placement_provider.dart';
import 'keep_alive_controller.dart';

/// Android's hold for storage node uploads (`StorageKeepAlive.kt`): a
/// user-initiated data transfer job on Android 14 and later, a dataSync
/// foreground service below. Either shows the progress notification and keeps
/// the process running in the background; the upload stays in Rust.
class AndroidKeepAlive implements KeepAliveBinding {
  static const channelName = 'hollow/storage_keep_alive';
  static const _channel = MethodChannel(channelName);

  AndroidKeepAlive({
    Future<void> Function(String method, Map<String, Object?>? args)? invoke,
    bool Function()? namesShown,
  }) : _invoke = invoke ?? ((m, a) => _channel.invokeMethod<void>(m, a)),
       namesShown = namesShown ?? (() => false);

  final Future<void> Function(String method, Map<String, Object?>? args)
  _invoke;

  /// Whether a phone notification may name the file now; App Lock or an
  /// unknown protection state hides it (`osContentAllowedProvider`), and the
  /// title turns to a plain "Hollow" (HOL-SEC-155).
  bool Function() namesShown;

  @override
  void start(KeepAliveView view) => _send('start', view);

  @override
  void update(KeepAliveView view) => _send('update', view);

  @override
  void stop() => _call('stop', null);

  @override
  void wipe() => _call('wipe', null);

  /// Android's word that the person stopped the hold from the Task Manager.
  static void listen(void Function() onStoppedByUser) {
    _channel.setMethodCallHandler((call) async {
      if (call.method == 'stoppedByUser') onStoppedByUser();
    });
  }

  static void unlisten() => _channel.setMethodCallHandler(null);

  void _send(String method, KeepAliveView view) {
    bool shown;
    try {
      shown = namesShown();
    } catch (_) {
      shown = false;
    }
    _call(method, {
      'name': shown ? view.name : '',
      'percent': view.percent,
      'preparing': view.preparing,
      'hidden': !shown,
      'sent': view.sentBytes,
      'total': view.totalBytes,
    });
  }

  void _call(String method, Map<String, Object?>? args) {
    try {
      _invoke(method, args).catchError((Object _) {});
    } catch (_) {}
  }
}

/// Rust's placement state for [fileIds] (a file this device has no job for, or
/// one other devices can still get from here, is left out); null while the store cannot be read.
Map<String, String>? openPlacementStates(List<String> fileIds) {
  try {
    return {
      for (final r in node_api.storageNodePlacements(fileIds: fileIds))
        if (r.nodeOnly) r.fileId: r.state,
    };
  } catch (_) {
    return null;
  }
}

/// The binding for this platform: only Android holds anything.
KeepAliveBinding keepAliveBindingFor({required bool android}) =>
    android ? AndroidKeepAlive() : const NoKeepAlive();

/// Whether this platform has the job and service: Android only.
final storageKeepAliveSupportedProvider = Provider<bool>(
  (_) => Platform.isAndroid,
);

/// Puts this platform's binding on [KeepAliveController] for as long as the
/// app's providers live, and re-posts the notification when App Lock changes
/// what it may say.
final storageKeepAliveProvider = Provider<void>((ref) {
  final controller = KeepAliveController.instance;
  final binding = keepAliveBindingFor(
    android: ref.watch(storageKeepAliveSupportedProvider),
  );
  if (binding is AndroidKeepAlive) {
    binding.namesShown = () => ref.read(osContentAllowedProvider);
    ref.listen<bool>(osContentAllowedProvider, (_, _) => controller.refresh());
    AndroidKeepAlive.listen(controller.onStoppedByUser);
    controller.placementTruth = openPlacementStates;
    controller.queuedFiles = () => {
          for (final p in ref.read(ownPlacementsProvider).values)
            if (p.nodeOnly && p.state == 'queued')
              p.fileId: ref.read(fileTransferProvider)[p.fileId]?.fileName ?? '',
        };
  }
  controller.binding = binding;
  ref.onDispose(() {
    controller.release();
    controller.placementTruth = null;
    controller.queuedFiles = null;
    if (binding is AndroidKeepAlive) AndroidKeepAlive.unlisten();
    controller.binding = const NoKeepAlive();
  });
});
