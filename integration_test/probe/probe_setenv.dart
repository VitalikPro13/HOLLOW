import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';

/// `{"op":"setenv","key":"HOLLOW_TEST_RELAY_FLOOR","value":"15"}`: sets a variable in
/// this process's real environment, where the Rust node reads it ([probeEnv] is a
/// Dart-side copy, and a phone app takes no environment from its launcher). Only
/// `HOLLOW_TEST_*` names.
String probeSetEnv(Map<String, dynamic> step) {
  final key = '${step['key'] ?? ''}';
  final value = '${step['value'] ?? ''}';
  if (!RegExp(r'^HOLLOW_TEST_[A-Z0-9_]+$').hasMatch(key)) {
    throw ArgumentError('setenv takes only HOLLOW_TEST_* names, not "$key"');
  }
  final ok = Platform.isWindows ? _setWindows(key, value) : _setPosix(key, value);
  if (!ok) throw StateError('setenv $key failed');
  return 'set $key';
}

bool _setPosix(String key, String value) {
  final set = DynamicLibrary.process().lookupFunction<
      Int32 Function(Pointer<Utf8>, Pointer<Utf8>, Int32),
      int Function(Pointer<Utf8>, Pointer<Utf8>, int)>('setenv');
  final k = key.toNativeUtf8(), v = value.toNativeUtf8();
  try {
    return set(k, v, 1) == 0;
  } finally {
    malloc.free(k);
    malloc.free(v);
  }
}

bool _setWindows(String key, String value) {
  final set = DynamicLibrary.open('kernel32.dll').lookupFunction<
      Int32 Function(Pointer<Utf16>, Pointer<Utf16>),
      int Function(Pointer<Utf16>, Pointer<Utf16>)>('SetEnvironmentVariableW');
  final k = key.toNativeUtf16(), v = value.toNativeUtf16();
  try {
    return set(k, v) != 0;
  } finally {
    malloc.free(k);
    malloc.free(v);
  }
}
