import 'dart:io';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

const _channel = MethodChannel('com.anonlisten.hollow/platform');

bool get _isAndroid => !kIsWeb && Platform.isAndroid;

int? _cachedSdkInt;

/// The Android API level (`Build.VERSION.SDK_INT`), cached after the first
/// call. Null off Android or if the query fails. Prime it once at startup so
/// synchronous callers (see [AndroidScreenAudioSupport]) have it ready.
Future<int?> androidSdkInt() async {
  if (!_isAndroid) return null;
  if (_cachedSdkInt != null) return _cachedSdkInt;
  try {
    _cachedSdkInt = await _channel.invokeMethod<int>('getSdkInt');
  } catch (_) {}
  return _cachedSdkInt;
}

/// The cached API level, or null if [androidSdkInt] hasn't resolved yet.
/// Synchronous — for UI that already primed the cache.
int? get androidSdkIntCached => _cachedSdkInt;

/// Opens the system notification settings page for Hollow. False off Android
/// or when the OS refused to show it.
Future<bool> openAndroidNotificationSettings() async {
  if (!_isAndroid) return false;
  try {
    return await _channel.invokeMethod<bool>('openNotificationSettings') ??
        false;
  } catch (_) {
    return false;
  }
}

/// Opens the system date and time settings. False off Android or when refused.
Future<bool> openAndroidDateSettings() async {
  if (!_isAndroid) return false;
  try {
    return await _channel.invokeMethod<bool>('openDateSettings') ?? false;
  } catch (_) {
    return false;
  }
}

/// The package that installed this APK (`com.android.vending` for Play), or
/// null off Android, on a sideload that reports nothing, or on failure. A store
/// always reports its own package, so null means "not a store".
Future<String?> androidInstallerPackage() async {
  if (!_isAndroid) return null;
  try {
    return await _channel.invokeMethod<String>('getInstallerPackage');
  } catch (_) {
    return null;
  }
}

/// The two country codes the phone's telephony reports, as given: the mobile
/// network it is on now, and the SIM's. Null off Android or when the read
/// fails. Gated on [defaultTargetPlatform] so tests can stand in for a phone.
Future<({String? network, String? sim})?> androidTelephonyCountries() async {
  if (kIsWeb || defaultTargetPlatform != TargetPlatform.android) return null;
  try {
    final m = await _channel
        .invokeMapMethod<String, Object?>('getTelephonyCountries');
    if (m == null) return null;
    final network = m['network'];
    final sim = m['sim'];
    return (
      network: network is String ? network : null,
      sim: sim is String ? sim : null,
    );
  } catch (_) {
    return null;
  }
}

/// This engine's place in its Android process (`EngineExit.role`):
/// "forwarded" (an activity that handed its intent on and is finishing),
/// "replaces" (an earlier engine came before it: the node it may have started
/// belongs to no live screen) or "first". Null elsewhere or on failure.
Future<String?> androidEngineRole() async {
  if (!_isAndroid) return null;
  try {
    return await _channel.invokeMethod<String>('engineRole');
  } catch (_) {
    return null;
  }
}

/// Names the live DM call for MainActivity, which hangs it up from Rust if
/// this engine dies with it; nulls clear it. Never throws.
Future<void> setAndroidHangUpTarget(String? peer, String? callId) async {
  if (!_isAndroid) return;
  try {
    await _channel.invokeMethod<void>(
        'setHangUpTarget', {'peer': peer, 'callId': callId});
  } catch (_) {}
}
