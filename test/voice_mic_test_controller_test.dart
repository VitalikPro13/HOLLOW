// The desktop microphone test: a take renders through the chain as set, and
// a settings change while the take is held renders it again with the new
// values (so Customize plays what the change sounds like).
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/mic_level_capture.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/voice/voice_chain_settings.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/ui/settings/voice_mic_test.dart';

import 'helpers/fake_mic.dart';

class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Future<void>.value();
}

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));

  late Directory dir;
  late FakeMic mic;
  late List<VoiceChainSettings> renders;
  late VoiceChainSettings current;
  late List<String> notes;

  setUp(() {
    final base = Platform.environment['HOLLOW_TEST_TMP'];
    dir = (base == null ? Directory.systemTemp : Directory(base))
        .createTempSync('v2ui_mictest_');
    MicTestController.tempDir = () => dir.path;
    mic = FakeMic([], closeDelay: Duration.zero);
    micPcmBackendFactory = () => mic;
    debugOverlayMic = overlayMicOn(FakeMic([]), resumeDelay: Duration.zero);
    renders = [];
    notes = [];
    current = VoiceChainSettings.defaults;
    MicTestController.render = (inPath, outPath, s) async {
      renders.add(s);
      File(outPath).writeAsBytesSync(File(inPath).readAsBytesSync());
      return true;
    };
  });
  tearDown(() {
    MicTestController.render = renderVoiceTake;
    micPcmBackendFactory = MicPcmBackend.forPlatform;
    if (dir.existsSync()) dir.deleteSync(recursive: true);
  });

  MicTestController controller({bool inCall = false}) => MicTestController(
        inCall: () => inCall,
        inputDeviceId: () => null,
        deviceName: (_) => null,
        settings: () => current,
        notify: (m, _) => notes.add(m),
      );

  test('a take renders with the settings as set, and again after a change',
      () async {
    final c = controller();
    await c.start();
    expect(c.recording, isTrue);
    for (var i = 0; i < 20; i++) {
      mic.feed(8000);
    }
    await Future<void>.delayed(Duration.zero);
    expect(c.levelDb.value, greaterThan(MicLevelCapture.silenceDb));
    await c.finish();
    expect(c.reviewing, isTrue);
    expect(c.processedPath, isNotNull);
    expect(renders.single.preset, VoicePreset.defaults);

    current = VoiceChainSettings.natural;
    c.settingsChanged();
    await Future<void>.delayed(const Duration(milliseconds: 200));
    c.settingsChanged();
    await Future<void>.delayed(const Duration(milliseconds: 200));
    expect(renders.length, 1, reason: 'waits for the changes to stop');
    await Future<void>.delayed(const Duration(milliseconds: 400));
    expect(renders.length, 2, reason: 'one render for a burst of changes');
    expect(renders.last.preset, VoicePreset.natural);
    c.dispose();
  });

  test('nothing renders again once the take is gone', () async {
    final c = controller();
    await c.start();
    for (var i = 0; i < 20; i++) {
      mic.feed(8000);
    }
    await Future<void>.delayed(Duration.zero);
    await c.finish();
    c.discard();
    c.settingsChanged();
    await Future<void>.delayed(const Duration(milliseconds: 500));
    expect(renders.length, 1);
    c.dispose();
  });

  test('in a call the test refuses and opens nothing', () async {
    final c = controller(inCall: true);
    await c.start();
    expect(c.recording, isFalse);
    expect(mic.opens, 0);
    expect(notes.single, contains('Leave the call'));
    c.dispose();
  });

  test('a double click opens one capture and gives one take', () async {
    final c = controller();
    await Future.wait([c.start(), c.start()]);
    expect(mic.opens, 1);
    for (var i = 0; i < 20; i++) {
      mic.feed(8000);
    }
    await Future<void>.delayed(Duration.zero);
    await Future.wait([c.finish(), c.finish()]);
    expect(notes, isEmpty, reason: 'no false "No audio arrived"');
    expect(renders.length, 1);
    c.dispose();
  });

  test('a call starting mid-recording stops the capture at once', () async {
    var inCall = false;
    final c = MicTestController(
      inCall: () => inCall,
      inputDeviceId: () => null,
      deviceName: (_) => null,
      settings: () => current,
      notify: (m, _) => notes.add(m),
    );
    await c.start();
    expect(c.recording, isTrue);
    inCall = true;
    await c.cancelForCall();
    expect(c.recording, isFalse);
    expect(mic.isOpen, isFalse);
    expect(c.reviewing, isFalse);
    expect(renders, isEmpty);
    expect(notes.single, contains('a call started'));
    c.dispose();
  });
}
