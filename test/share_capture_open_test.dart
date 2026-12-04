import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';

/// Opening a desktop share (or moving one to a new source) asks the native
/// side only to re-list the sources, never for a fresh thumbnail of every
/// screen and window: on Windows each of those is a full-size capture and JPEG
/// on the list's thread, which the next enumeration waits behind on the
/// platform thread (the app froze for minutes on the fleet, #172).
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const channel = MethodChannel('FlutterWebRTC.Method');

  test('a desktop share start re-lists sources without a thumbnail round',
      () async {
    final calls = <String>[];
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (call) async {
      calls.add(call.method);
      switch (call.method) {
        case 'getDesktopSources':
          return {'sources': []};
        case 'updateDesktopSources':
          return {'result': true};
        case 'getDisplayMedia':
          return {
            'streamId': 'share-1',
            'audioTracks': [],
            'videoTracks': [
              {'id': 'v1', 'label': 'v1', 'kind': 'video', 'enabled': true},
            ],
          };
      }
      return null;
    });
    addTearDown(() => TestDefaultBinaryMessengerBinding
        .instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, null));

    final stream = await ShareCapture.open(
        sourceId: '0', width: 1920, height: 1080, fps: 30, shareAudio: false);

    expect(stream.id, 'share-1');
    expect(calls, isNot(contains('getDesktopSources')),
        reason: 'a full thumbnail round queued ahead of the platform thread');
    expect(calls.where((m) => m != 'initialize'),
        ['updateDesktopSources', 'getDisplayMedia']);
  });
}
