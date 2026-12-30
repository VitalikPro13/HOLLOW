import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// Background blur (#31) is promised for every camera, so no code may open one
/// past `openCameraCapture`, and no owner may forget to ask for the choice.
void main() {
  const door = 'lib/src/core/services/camera_open.dart';
  const services = [
    'lib/src/core/services/voice_service.dart',
    'lib/src/core/services/voice_channel_service.dart',
  ];

  /// [path] without its comments.
  String read(String path) => File(path)
      .readAsStringSync()
      .replaceAll('\r\n', '\n')
      .split('\n')
      .where((l) => !l.trimLeft().startsWith('//'))
      .join('\n');

  final all = {
    for (final f in Directory('lib').listSync(recursive: true))
      if (f is File &&
          f.path.endsWith('.dart') &&
          !f.path.replaceAll(r'\', '/').contains('/src/rust/'))
        f.path.replaceAll(r'\', '/'): read(f.path),
  };

  /// The argument list opening at [open].
  String arguments(String src, int open) {
    var depth = 0;
    for (var i = open; i < src.length; i++) {
      if (src[i] == '(') depth++;
      if (src[i] == ')' && --depth == 0) return src.substring(open, i + 1);
    }
    return '';
  }

  test('a camera is captured in one place', () {
    final cameras = <String>[];
    for (final MapEntry(key: path, value: src) in all.entries) {
      for (final m in RegExp(r'\.getUserMedia\b').allMatches(src)) {
        final asked = arguments(src, m.end);
        if (asked.contains("'video': false")) continue;
        // The services' own wrapper, for the microphone alone (below).
        if (services.contains(path) && asked == '(constraints)') continue;
        cameras.add('$path $asked');
      }
      expect(src, isNot(contains('Helper.openCamera')), reason: path);
      if (path != door) {
        expect(src.contains('cameraCaptureConstraints('),
            path == 'lib/src/core/services/camera_quality.dart',
            reason: '$path builds a camera request of its own');
      }
    }
    expect(cameras, ["$door ({'audio': false, 'video': video})"]);
  });

  test('the services\' own capture is the microphone\'s', () {
    for (final path in services) {
      final src = all[path]!;
      expect('getUserMedia(constraints)'.allMatches(src), hasLength(1));
      expect(RegExp(r'await _capture\(').allMatches(src), hasLength(1));
      for (final m in RegExp(r"'video': *([^,}\n]+)").allMatches(src)) {
        expect(m.group(1), 'false', reason: path);
      }
    }
  });

  test('a camera\'s lens is changed under the watch', () {
    for (final MapEntry(key: path, value: src) in all.entries) {
      expect('Helper.switchCamera('.allMatches(src).length,
          'flipping(() => Helper.switchCamera('.allMatches(src).length,
          reason: path);
    }
  });

  test('the call and the room ask for the choice and hear of a new one', () {
    for (final path in [
      'lib/src/core/providers/call_provider.dart',
      'lib/src/core/providers/voice_channel_provider.dart',
    ]) {
      for (final line in ['blur.saved', 'blur.live', 'blur.problem']) {
        expect(line.allMatches(all[path]!), hasLength(1), reason: path);
      }
      expect('listenToCameraBlur('.allMatches(all[path]!), hasLength(1),
          reason: path);
    }
  });

  test('the shell tells what the blur did to the camera', () {
    final shell = all['lib/src/ui/shell/hollow_shell.dart']!;
    expect(shell, contains('ref.listenManual(cameraBlurNewsProvider,'));
    expect(shell, contains('showCameraBlurNews(context, news)'));
  });

  test('only the person\'s press says off', () {
    for (final MapEntry(key: path, value: src) in all.entries) {
      if (path == 'lib/src/core/services/camera_blur.dart') continue;
      expect(src, isNot(contains('cameraBlurSet(')), reason: path);
    }
  });
}
