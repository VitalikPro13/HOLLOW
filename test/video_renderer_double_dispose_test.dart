import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('two overlapping disposes release the native renderer once', () async {
    var disposeCalls = 0;
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(
      const MethodChannel('FlutterWebRTC.Method'),
      (call) async {
        switch (call.method) {
          case 'createVideoRenderer':
            return <String, dynamic>{'textureId': 7};
          case 'videoRendererDispose':
            disposeCalls++;
            if (disposeCalls > 1) {
              throw PlatformException(code: 'gone', message: 'no renderer');
            }
            await Future<void>.delayed(const Duration(milliseconds: 10));
            return null;
        }
        return null;
      },
    );
    messenger.setMockStreamHandler(
      const EventChannel('FlutterWebRTC/Texture7'),
      MockStreamHandler.inline(onListen: (_, __) {}),
    );

    final renderer = RTCVideoRenderer();
    await renderer.initialize();
    await Future.wait([renderer.dispose(), renderer.dispose()]);

    expect(disposeCalls, 1);
  });
}
