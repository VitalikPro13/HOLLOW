import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';

final class _Cookie extends Struct {
  @Uint32()
  external int sequence;
}

final class _AtomReply extends Struct {
  @Uint8()
  external int responseType;
  @Uint8()
  external int pad0;
  @Uint16()
  external int sequence;
  @Uint32()
  external int length;
  @Uint32()
  external int atom;
}

final class _PropertyReply extends Struct {
  @Uint8()
  external int responseType;
  @Uint8()
  external int format;
  @Uint16()
  external int sequence;
  @Uint32()
  external int length;
  @Uint32()
  external int type;
}

typedef _ConnectC = Pointer<Void> Function(Pointer<Utf8>, Pointer<Int32>);
typedef _HasErrorC = Int32 Function(Pointer<Void>);
typedef _HasErrorDart = int Function(Pointer<Void>);
typedef _InternAtomC =
    _Cookie Function(Pointer<Void>, Uint8, Uint16, Pointer<Utf8>);
typedef _InternAtomDart =
    _Cookie Function(Pointer<Void>, int, int, Pointer<Utf8>);
typedef _InternAtomReplyC =
    Pointer<_AtomReply> Function(
      Pointer<Void>,
      _Cookie,
      Pointer<Pointer<Void>>,
    );
typedef _GetPropertyC =
    _Cookie Function(
      Pointer<Void>,
      Uint8,
      Uint32,
      Uint32,
      Uint32,
      Uint32,
      Uint32,
    );
typedef _GetPropertyDart =
    _Cookie Function(Pointer<Void>, int, int, int, int, int, int);
typedef _GetPropertyReplyC =
    Pointer<_PropertyReply> Function(
      Pointer<Void>,
      _Cookie,
      Pointer<Pointer<Void>>,
    );
typedef _ValueLengthC = Int32 Function(Pointer<_PropertyReply>);
typedef _ValueLengthDart = int Function(Pointer<_PropertyReply>);
typedef _ValueC = Pointer<Uint32> Function(Pointer<_PropertyReply>);

/// The process that owns an X11 window, read from its `_NET_WM_PID`.
///
/// Through xcb on a private connection: an X error (a window closed since it
/// was listed) comes back as a value, where Xlib's process-wide handler would
/// end the app.
class X11WindowOwner {
  static const _cardinal = 6; // XCB_ATOM_CARDINAL

  static bool _tried = false;
  static bool _ready = false;
  static Pointer<Void> _conn = nullptr;
  static int _netWmPid = 0;
  static late final _HasErrorDart _hasError;
  static late final _GetPropertyDart _getProperty;
  static late final Pointer<_PropertyReply> Function(
    Pointer<Void>,
    _Cookie,
    Pointer<Pointer<Void>>,
  )
  _getPropertyReply;
  static late final _ValueLengthDart _valueLength;
  static late final Pointer<Uint32> Function(Pointer<_PropertyReply>) _value;

  /// The owner's pid, or 0 when unknown (no X display, no such window, no
  /// `_NET_WM_PID`).
  static int pidOf(int window) {
    if (!Platform.isLinux || window <= 0 || window > 0xFFFFFFFF) return 0;
    if (!_open()) return 0;
    final err = calloc<Pointer<Void>>();
    try {
      final cookie = _getProperty(_conn, 0, window, _netWmPid, _cardinal, 0, 1);
      final reply = _getPropertyReply(_conn, cookie, err);
      if (err.value != nullptr) malloc.free(err.value);
      if (reply == nullptr) return 0;
      try {
        final ok =
            reply.ref.type == _cardinal &&
            reply.ref.format == 32 &&
            _valueLength(reply) == 4; // bytes, one CARDINAL
        return ok ? _value(reply).value : 0;
      } finally {
        malloc.free(reply);
      }
    } catch (_) {
      return 0;
    } finally {
      calloc.free(err);
    }
  }

  static bool _open() {
    if (_tried) return _ready && _hasError(_conn) == 0;
    _tried = true;
    try {
      final xcb = DynamicLibrary.open('libxcb.so.1');
      final connect = xcb.lookupFunction<_ConnectC, _ConnectC>('xcb_connect');
      _hasError = xcb.lookupFunction<_HasErrorC, _HasErrorDart>(
        'xcb_connection_has_error',
      );
      final internAtom = xcb.lookupFunction<_InternAtomC, _InternAtomDart>(
        'xcb_intern_atom',
      );
      final internAtomReply = xcb
          .lookupFunction<_InternAtomReplyC, _InternAtomReplyC>(
            'xcb_intern_atom_reply',
          );
      _getProperty = xcb.lookupFunction<_GetPropertyC, _GetPropertyDart>(
        'xcb_get_property',
      );
      _getPropertyReply = xcb
          .lookupFunction<_GetPropertyReplyC, _GetPropertyReplyC>(
            'xcb_get_property_reply',
          );
      _valueLength = xcb.lookupFunction<_ValueLengthC, _ValueLengthDart>(
        'xcb_get_property_value_length',
      );
      _value = xcb.lookupFunction<_ValueC, _ValueC>('xcb_get_property_value');

      final conn = connect(nullptr, nullptr);
      // xcb_connect never returns null: a failed one reports an error.
      if (conn == nullptr || _hasError(conn) != 0) return false;
      _conn = conn;
      final name = '_NET_WM_PID'.toNativeUtf8();
      final err = calloc<Pointer<Void>>();
      try {
        final reply = internAtomReply(
          conn,
          internAtom(conn, 1, name.length, name),
          err,
        );
        if (err.value != nullptr) malloc.free(err.value);
        if (reply == nullptr) return false;
        _netWmPid = reply.ref.atom;
        malloc.free(reply);
      } finally {
        calloc.free(err);
        malloc.free(name);
      }
      _ready = _netWmPid != 0;
      return _ready;
    } catch (_) {
      return false;
    }
  }
}
