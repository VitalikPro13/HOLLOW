import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:flutter_webrtc/src/native/media_stream_track_impl.dart';
import 'package:flutter_webrtc/src/native/mediadevices_impl.dart';

// #165: a desktop capture whose source is gone (the shared window closed)
// reports `desktopCaptureEnded`; the app's share pollers read `muted` and stop
// the share the way the Stop sharing button does.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  const events = MethodChannel('FlutterWebRTC.Event');
  const methods = MethodChannel('FlutterWebRTC.Method');

  setUp(() {
    messenger.setMockMethodCallHandler(events, (_) async => null);
    messenger.setMockMethodCallHandler(methods, (_) async => null);
  });

  tearDown(() {
    messenger.setMockMethodCallHandler(events, null);
    messenger.setMockMethodCallHandler(methods, null);
  });

  MediaStreamTrackNative video(String id) =>
      MediaStreamTrackNative(id, id, 'video', true, 'local');

  void ended(String trackId) => MediaDeviceNative.instance.handleEvent(
        'desktopCaptureEnded',
        <dynamic, dynamic>{'event': 'desktopCaptureEnded', 'trackId': trackId},
      );

  test('an ended desktop capture mutes only its own track', () {
    final shared = video('share-a');
    final other = video('share-b');
    expect(shared.muted, isFalse);

    ended('share-a');

    expect(shared.muted, isTrue);
    expect(other.muted, isFalse);
  });

  test('a later Dart object for the same track reads it ended too', () {
    ended('share-c');
    expect(video('share-c').muted, isTrue);
  });

  test('stopping the track forgets the ended mark', () async {
    final shared = video('share-d');
    ended('share-d');
    expect(shared.muted, isTrue);

    await shared.stop();

    expect(video('share-d').muted, isFalse);
  });

  test('an ended event arriving after the track stopped is ignored', () async {
    final shared = video('share-f');
    await shared.stop();

    ended('share-f');

    expect(shared.muted, isFalse);
    expect(video('share-f').muted, isFalse);
  });

  test('an event without a track id changes nothing', () {
    MediaDeviceNative.instance.handleEvent(
      'desktopCaptureEnded',
      <dynamic, dynamic>{'event': 'desktopCaptureEnded'},
    );
    expect(video('share-e').muted, isFalse);
  });
}
