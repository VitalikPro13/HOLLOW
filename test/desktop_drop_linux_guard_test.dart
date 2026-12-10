import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// Source scan of the vendored desktop_drop Linux plugin (#169). Dolphin hands
/// every drag to the FileTransfer portal and stops the transfer as soon as the
/// drop finishes; upstream finished the drop first and let Dart ask the portal
/// afterwards, so a KDE drop delivered nothing.
String _read(String path) =>
    File(path).readAsStringSync().replaceAll('\r\n', '\n');

const _pluginDir = 'packages/desktop_drop';
const _plugin = '$_pluginDir/linux/desktop_drop_plugin.cc';

/// The body of the C function [name], braces balanced.
String _body(String source, String name) {
  final start = RegExp('\\b$name\\([^)]*\\)\\s*\\{').firstMatch(source);
  expect(start, isNotNull, reason: '$name is gone from $_plugin');
  var depth = 1;
  var end = start!.end;
  for (; depth > 0; end++) {
    if (source[end] == '{') depth++;
    if (source[end] == '}') depth--;
  }
  return source.substring(start.end, end);
}

int _count(String body, String needle) => needle.allMatches(body).length;

void main() {
  test('the app builds the vendored plugin, not the pub.dev one', () {
    final pubspec = _read('pubspec.yaml');
    expect(pubspec, contains('\ndependency_overrides:'));
    final overrides = pubspec.substring(
      pubspec.indexOf('\ndependency_overrides:'),
    );
    expect(
      overrides,
      matches(RegExp(r'\n  desktop_drop:\s*\n\s*path: ' '$_pluginDir')),
    );
    expect(File('$_pluginDir/LICENSE').existsSync(), isTrue);
    // The Dart portal lookup is dead on Linux on purpose; nobody revives it.
    expect(_read('$_pluginDir/README.md'), contains('unreachable'));
  });

  test('GTK never finishes a drop on its own', () {
    final source = _read(_plugin);
    expect(source, isNot(contains('GTK_DEST_DEFAULT_ALL')));
    expect(source, isNot(contains('GTK_DEST_DEFAULT_DROP')));
    expect(source, contains('"drag-drop"'));
  });

  test('the portal is asked before the drop finishes, never from Dart', () {
    final source = _read(_plugin);
    final received = _body(source, 'on_drag_data_received');
    // Upstream forwarded the bare key for Dart to resolve after the drop.
    expect(received, isNot(contains('performOperation_portal')));
    expect(received, contains('start_pending('));
    expect(received, contains('g_utf8_validate('));

    // The key is resolved off the main loop and the drop ends in the reply.
    expect(source, isNot(contains('call_sync')));
    expect(_body(source, 'on_session_bus'), contains('"RetrieveFiles"'));
    final reply = _body(source, 'on_portal_files_retrieved');
    expect(reply, contains('finish_pending(TRUE)'));
    expect(reply, contains('pending_fallback()'));

    final timeout = RegExp(r'kPortalTimeoutMs = (\d+);').firstMatch(source);
    expect(int.parse(timeout!.group(1)!), lessThanOrEqualTo(2000));
  });

  test('a portal failure asks for the URI list before giving up', () {
    final fallback = _body(_read(_plugin), 'pending_fallback');
    expect(fallback, contains('gtk_target_list_add_uri_targets'));
    expect(fallback, contains('gtk_drag_get_data('));
    expect(fallback, contains('finish_pending(FALSE)'));
  });

  test('every drop is finished exactly once, by its own path', () {
    final source = _read(_plugin);
    // A pending drop ends only in finish_pending, which finishes and frees it
    // once; it is the only place `pending` is cleared.
    final finish = _body(source, 'finish_pending');
    expect(_count(finish, 'gtk_drag_finish('), 1);
    expect(RegExp(r'^\s+pending = nullptr;', multiLine: true)
            .allMatches(source)
            .length,
        1);
    expect(finish, contains('pending = nullptr;'));
    expect(_count(finish, 'g_free(drop)'), 1);

    // Every other gtk_drag_finish sits on a path that finishes a drop that
    // never became pending.
    expect(_count(source, 'gtk_drag_finish('), 1 + 2 + 2);
    final drop = _body(source, 'on_drag_drop');
    expect(_count(drop, 'gtk_drag_finish('), 2);
    expect(_count(drop, 'return TRUE;'), _count(drop, 'return'));
    final received = _body(source, 'on_drag_data_received');
    expect(_count(received, 'gtk_drag_finish('), 2);

    // The async steps end in exactly one of: finish, fallback, next call.
    final bus = _body(source, 'on_session_bus');
    expect(_count(bus, 'pending_fallback()'), 1);
    expect(_count(bus, 'g_dbus_connection_call('), 1);
    final reply = _body(source, 'on_portal_files_retrieved');
    expect(
        _count(reply, 'finish_pending(') + _count(reply, 'pending_fallback()'),
        2);
  });

  test('a newer drag never gets mixed into a pending drop', () {
    final source = _read(_plugin);
    // While a drop is pending, a new drag is refused and supersedes it.
    final motion = _body(source, 'on_drag_motion');
    expect(motion, contains('gdk_drag_status('));
    expect(motion, contains('drag_generation++'));
    expect(motion.indexOf('pending != nullptr'),
        lessThan(motion.indexOf('"updated"')));
    expect(_body(source, 'on_drag_drop'), contains('pending != nullptr'));
    // A superseded drop asks for nothing more ...
    expect(
        _body(source, 'pending_fallback'), contains('!pending_is_current()'));
    expect(_body(source, 'on_drag_data_received'),
        contains('pending_is_current()'));
    // ... and leaves alone a context that now speaks for the newer drag.
    expect(_body(source, 'finish_pending'), contains('!= motion_context'));
    // The view's death is noticed, not guessed from in_destruction.
    expect(source, isNot(contains('gtk_widget_in_destruction')));
    expect(source, contains('"destroy"'));
    expect(_body(source, 'pending_fallback'), contains('view_alive'));
  });
}
