import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';
import 'package:flutter/foundation.dart';

/// How long the whole computer has had no input, read on this device only and told to no
/// one (#109).
abstract class SystemIdle {
  /// Null when it cannot be read now: the caller then takes nobody for away.
  Duration? idleFor();

  /// Null where no system time can be trusted: phones, and Wayland, where Hollow runs
  /// through XWayland and X11 only hears of input to X11 windows, so someone busy in
  /// another app would read as away.
  static SystemIdle? forPlatform() {
    try {
      if (Platform.isWindows) return _WindowsIdle();
      if (Platform.isMacOS) return _MacIdle();
      if (Platform.isLinux && linuxIdleAllowed(Platform.environment)) {
        return _X11Idle.tryCreate();
      }
    } catch (_) {}
    return null;
  }
}

/// Whether this device can tell that its person is away, and why not.
enum IdleSupport {
  works,

  /// A phone never says, and nobody expects it to.
  phone,
  wayland,

  /// A computer whose idle time cannot be read.
  missing;

  static IdleSupport of(SystemIdle? source) {
    if (source != null) return works;
    if (Platform.isAndroid || Platform.isIOS) return phone;
    return Platform.isLinux && !linuxIdleAllowed(Platform.environment)
        ? wayland
        : missing;
  }
}

/// Whether this Linux session is X11 beyond doubt.
@visibleForTesting
bool linuxIdleAllowed(Map<String, String> env) =>
    env['XDG_SESSION_TYPE'] != 'wayland' &&
    env['WAYLAND_DISPLAY'] == null &&
    env['DISPLAY'] != null;

/// Both ticks are the low 32 bits of the uptime, which wrap every 49.7 days.
@visibleForTesting
Duration windowsIdle({required int now, required int lastInput}) =>
    Duration(milliseconds: (now - lastInput) & 0xFFFFFFFF);

final class _LastInputInfo extends Struct {
  @Uint32()
  external int cbSize;
  @Uint32()
  external int dwTime;
}

class _WindowsIdle implements SystemIdle {
  _WindowsIdle()
      : _lastInput = DynamicLibrary.open('user32.dll').lookupFunction<
            Int32 Function(Pointer<_LastInputInfo>),
            int Function(Pointer<_LastInputInfo>)>('GetLastInputInfo'),
        _tick = DynamicLibrary.open('kernel32.dll')
            .lookupFunction<Uint32 Function(), int Function()>('GetTickCount');

  final int Function(Pointer<_LastInputInfo>) _lastInput;
  final int Function() _tick;

  @override
  Duration? idleFor() {
    final info = calloc<_LastInputInfo>();
    try {
      info.ref.cbSize = sizeOf<_LastInputInfo>();
      if (_lastInput(info) == 0) return null;
      return windowsIdle(now: _tick(), lastInput: info.ref.dwTime);
    } finally {
      calloc.free(info);
    }
  }
}

class _MacIdle implements SystemIdle {
  _MacIdle()
      : _seconds = DynamicLibrary.open(
                '/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics')
            .lookupFunction<Double Function(Int32, Uint32),
                double Function(int, int)>(
                'CGEventSourceSecondsSinceLastEventType');

  final double Function(int, int) _seconds;

  @override
  Duration? idleFor() {
    // kCGEventSourceStateCombinedSessionState, kCGAnyInputEventType.
    final seconds = _seconds(0, 0xFFFFFFFF);
    if (!seconds.isFinite || seconds < 0) return null;
    return Duration(milliseconds: (seconds * 1000).round());
  }
}

final class _ScreenSaverInfo extends Struct {
  @UnsignedLong()
  external int window;
  @Int()
  external int state;
  @Int()
  external int kind;
  @UnsignedLong()
  external int tilOrSince;
  @UnsignedLong()
  external int idle;
  @UnsignedLong()
  external int eventMask;
}

class _X11Idle implements SystemIdle {
  _X11Idle._(this._display, this._root, this._query);

  // A connection of its own, never GTK's, kept for the app's life.
  final Pointer<Void> _display;
  final int _root;
  final int Function(Pointer<Void>, int, Pointer<_ScreenSaverInfo>) _query;

  static _X11Idle? tryCreate() {
    final x11 = DynamicLibrary.open('libX11.so.6');
    final query = DynamicLibrary.open('libXss.so.1').lookupFunction<
        Int Function(Pointer<Void>, UnsignedLong, Pointer<_ScreenSaverInfo>),
        int Function(Pointer<Void>, int,
            Pointer<_ScreenSaverInfo>)>('XScreenSaverQueryInfo');
    final display = x11.lookupFunction<Pointer<Void> Function(Pointer<Utf8>),
        Pointer<Void> Function(Pointer<Utf8>)>('XOpenDisplay')(nullptr);
    if (display == nullptr) return null;
    final root = x11.lookupFunction<UnsignedLong Function(Pointer<Void>),
        int Function(Pointer<Void>)>('XDefaultRootWindow')(display);
    return _X11Idle._(display, root, query);
  }

  @override
  Duration? idleFor() {
    final info = calloc<_ScreenSaverInfo>();
    try {
      if (_query(_display, _root, info) == 0) return null;
      return Duration(milliseconds: info.ref.idle);
    } finally {
      calloc.free(info);
    }
  }
}
