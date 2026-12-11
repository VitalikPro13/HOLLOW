import 'dart:io' show Platform;

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../providers/os_call_provider.dart';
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
  /// unknown protection state hides it (`osContentAllowedProvider`).
  bool Function() namesShown;

  @override
  void start(String fileName, int percent) => _send('start', fileName, percent);

  @override
  void update(String fileName, int percent) =>
      _send('update', fileName, percent);

  @override
  void stop() => _call('stop', null);

  void _send(String method, String fileName, int percent) {
    bool shown;
    try {
      shown = namesShown();
    } catch (_) {
      shown = false;
    }
    _call(method, {'name': shown ? fileName : '', 'percent': percent});
  }

  void _call(String method, Map<String, Object?>? args) {
    try {
      _invoke(method, args).catchError((Object _) {});
    } catch (_) {}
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
  }
  controller.binding = binding;
  ref.onDispose(() {
    controller.stopAll();
    controller.binding = const NoKeepAlive();
  });
});
