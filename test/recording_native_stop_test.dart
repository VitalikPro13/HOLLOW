/// The native recorder's stop answer (#171): macOS answers a map carrying the
/// writer's counts (how much of the call's sound and the mic reached the
/// file), Windows answers `true`. Both are a successful stop; a map read as a
/// bool would throw and turn every saved macOS recording into a failure.
///
/// A received share's sound reaches a macOS recording through the recorder
/// (macOS leaves Hollow and its playback helper out of every system tap):
/// the bare Opus of each playable packet, at the volume we hear it.
library;

import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:hollow/src/core/services/recording_service.dart';
import 'package:hollow/src/core/services/screen_audio_receiver.dart';
import 'package:hollow/src/core/services/screen_audio_renderer.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const channel = MethodChannel('FlutterWebRTC.Method');

  void answer(Object? value) {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (call) async => value);
  }

  tearDown(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, null);
  });

  test('a macOS stop hands its writer counts to the log', () async {
    answer({'ok': true, 'diag': 'audio=96000 sys=96000(peak 0.250)'});
    expect(
      await RecordingService.nativeStop('hollowMacStopScreenRecord'),
      'audio=96000 sys=96000(peak 0.250)',
    );
  });

  test('a Windows stop answers true and has nothing to log', () async {
    answer(true);
    expect(
      await RecordingService.nativeStop('hollowWinStopScreenRecord'),
      isNull,
    );
  });

  test('a failed stop still reaches the caller as a platform error', () async {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (call) async {
          throw PlatformException(code: 'STOP_FAILED', message: 'no frames');
        });
    expect(
      RecordingService.nativeStop('hollowMacStopScreenRecord'),
      throwsA(isA<PlatformException>()),
    );
  });

  test('the macOS recorder never opens an audio device of its own', () {
    // Opening a Bluetooth headset's mic switches it to its call profile
    // (24 kHz) and WebRTC's macOS device module then plays the call at half
    // speed (NEW4, Dec 3): our voice comes from WebRTC's capture adapter.
    const dir =
        'packages/flutter_webrtc/macos/flutter_webrtc/Sources/flutter_webrtc';
    for (final name in ['MacScreenRecorder.m', 'MacRecordingAudio.m']) {
      final src = File('$dir/$name')
          .readAsStringSync()
          .split('\n')
          .where((l) => !l.trimLeft().startsWith('//'))
          .join('\n');
      for (final api in [
        'AVCaptureSession',
        'AVCaptureDevice',
        'AVCaptureAudioDataOutput',
        'AVAudioEngine',
        'AudioDeviceStart',
        'AudioOutputUnitStart',
        'AudioQueueStart',
        'AudioHardwareCreateProcessTap',
      ]) {
        expect(src.contains(api), isFalse, reason: '$name uses $api');
      }
    }
    final recorder = File('$dir/MacScreenRecorder.m').readAsStringSync();
    expect(recorder, contains('capturePostProcessingAdapter addAudioRenderer'));
  });

  group('share sound into a macOS recording', () {
    final calls = <MethodCall>[];
    late RecordingService service;

    setUp(() {
      calls.clear();
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, (call) async {
            calls.add(call);
            return null;
          });
      service = RecordingService.internal();
      RecordingService.debugIsMacOS = true;
    });

    tearDown(() {
      RecordingService.debugIsMacOS = false;
      RecordingService.debugOverride = null;
    });

    final packet = Uint8List.fromList([1, 0, 0, 0, 0xF8, 0xAA, 0xBB]);

    test('nothing is sent while no recording runs', () async {
      service.sharePacket('share-1', packet, 1.0);
      await Future<void>.delayed(Duration.zero);
      expect(calls, isEmpty);
    });

    test('a recording gets the bare Opus at the volume we hear', () async {
      service.debugNativeRecording = true;
      service.debugSharesInProcess = true;
      service.sharePacket('share-1', packet, 0.4);
      await Future<void>.delayed(Duration.zero);
      expect(calls.single.method, 'hollowMacRecordSharePacket');
      final args = calls.single.arguments as Map;
      expect(args['key'], 'share-1');
      expect(args['packet'], [0xF8, 0xAA, 0xBB]);
      expect(args['gain'], 0.4);
    });

    test('a control frame or a packet with no Opus never reaches it', () async {
      service.debugNativeRecording = true;
      service.debugSharesInProcess = true;
      service.sharePacket(
        'share-1',
        Uint8List.fromList([0xFF, 0xFF, 0xFF, 0xFF, 1, 0, 0, 0]),
        1.0,
      );
      service.sharePacket('share-1', Uint8List.fromList([1, 0, 0, 0]), 1.0);
      await Future<void>.delayed(Duration.zero);
      expect(calls, isEmpty);
    });

    test(
      'Windows records share sound from its loopback, nothing is sent',
      () async {
        RecordingService.debugIsMacOS = false;
        service.debugNativeRecording = true;
        service.debugSharesInProcess = true;
        service.sharePacket('share-1', packet, 1.0);
        await Future<void>.delayed(Duration.zero);
        expect(calls, isEmpty);
      },
    );

    test(
      'before macOS 26 the system tap hears the helper, nothing is sent',
      () async {
        service.debugNativeRecording = true;
        service.debugSharesInProcess = false;
        service.sharePacket('share-1', packet, 1.0);
        service.shareEnded('share-1');
        await Future<void>.delayed(Duration.zero);
        expect(calls, isEmpty);
      },
    );

    test(
      'the receiver hands over what the helper plays, at its level',
      () async {
        final tap = _ShareTap();
        RecordingService.debugOverride = tap;
        final receiver = ScreenAudioReceiver.desktopFor(_FakeHelper());
        expect(await receiver.start(), isTrue);
        receiver.setGain(0.25);
        receiver.pushPacket(packet);
        await receiver.stop();
        expect(tap.packets.single.$2, 0.25);
        expect(tap.packets.single.$1, startsWith('share-'));
        expect(tap.ended, [tap.packets.single.$1]);
      },
    );

    test(
      'nothing reaches a recording before the share level is attached',
      () async {
        final tap = _ShareTap();
        RecordingService.debugOverride = tap;
        final receiver = ScreenAudioReceiver.desktopFor(_FakeHelper());
        await receiver.start();
        receiver.pushPacket(packet);
        receiver.setGain(0.0);
        receiver.pushPacket(packet);
        expect(tap.packets, isEmpty);
      },
    );

    test(
      'nothing reaches a recording while the helper does not play',
      () async {
        final tap = _ShareTap();
        RecordingService.debugOverride = tap;
        final receiver = ScreenAudioReceiver.desktopFor(
          _FakeHelper()..startsOk = false,
        );
        expect(await receiver.start(), isFalse);
        receiver.setGain(1.0);
        receiver.pushPacket(packet);
        expect(tap.packets, isEmpty);
        expect(
          tap.ended,
          hasLength(1),
          reason: 'a failed start frees the slot',
        );
      },
    );
  });
}

class _ShareTap extends RecordingService {
  _ShareTap() : super.internal();

  final List<(String, double)> packets = [];
  final List<String> ended = [];

  @override
  void sharePacket(String key, Uint8List packet, double gain) =>
      packets.add((key, gain));

  @override
  void shareEnded(String key) => ended.add(key);
}

class _FakeHelper extends ScreenAudioRenderer {
  bool startsOk = true;
  bool _on = false;

  @override
  bool get isActive => _on;

  @override
  Future<bool> start() async => _on = startsOk;

  @override
  void pushPacket(Uint8List packet) {}

  @override
  void setGain(double gain) {}

  @override
  Future<void> stop() async => _on = false;
}
