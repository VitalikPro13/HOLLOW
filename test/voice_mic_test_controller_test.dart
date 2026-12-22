// The desktop microphone test: a take renders through the chain as set, and
// a settings change while the take is held renders it again with the new
// values (so Customize plays what the change sounds like).
import 'dart:async';
import 'dart:io';

import 'package:fake_async/fake_async.dart';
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
    // Fake time: the debounce (400 ms) is judged exactly, never against a
    // loaded machine's timer slack.
    fakeAsync((time) {
      c.settingsChanged();
      time.elapse(const Duration(milliseconds: 300));
      c.settingsChanged();
      time.elapse(const Duration(milliseconds: 399));
      expect(renders.length, 1, reason: 'waits for the changes to stop');
      time.elapse(const Duration(milliseconds: 1));
      expect(renders.length, 2, reason: 'one render for a burst of changes');
      time.elapse(const Duration(seconds: 2));
      expect(renders.length, 2, reason: 'and no other');
    });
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
    fakeAsync((time) {
      c.settingsChanged();
      time.elapse(const Duration(seconds: 2));
    });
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

  // #203: a re-render keeps the review on screen, so its buttons stay live.
  group('during a re-render', () {
    Future<MicTestController> held() async {
      final c = controller();
      await c.start();
      for (var i = 0; i < 20; i++) {
        mic.feed(8000);
      }
      await Future<void>.delayed(Duration.zero);
      await c.finish();
      return c;
    }

    late Completer<void> gate;
    Future<void> slowRenders() async {
      gate = Completer<void>();
      MicTestController.render = (inPath, outPath, s) async {
        renders.add(s);
        await gate.future;
        File(outPath).writeAsBytesSync(File(inPath).readAsBytesSync());
        return true;
      };
    }

    Future<void> startRerender(MicTestController c) async {
      current = VoiceChainSettings.natural;
      c.settingsChanged();
      // The re-render starts 400 ms after the change; a loaded runner fires that
      // timer late, so wait for it rather than a fixed 450 ms.
      final deadline = DateTime.now().add(const Duration(seconds: 5));
      while (!c.rendering && DateTime.now().isBefore(deadline)) {
        await Future<void>.delayed(const Duration(milliseconds: 25));
      }
      expect(c.rendering, isTrue);
    }

    test('the review stays, the old take plays, the mic stays free', () async {
      final c = await held();
      final before = c.processedPath;
      await slowRenders();
      await startRerender(c);
      expect(c.rerendering, isTrue);
      expect(c.reviewing, isTrue);
      expect(c.idle, isFalse);
      expect(c.busy, isFalse, reason: 'an offline render holds no device');
      expect(c.processedPath, before);
      expect(File(before!).existsSync(), isTrue);

      gate.complete();
      await Future<void>.delayed(const Duration(milliseconds: 50));
      expect(c.rendering, isFalse);
      expect(c.processedPath, isNot(before));
      expect(File(c.processedPath!).existsSync(), isTrue);
      expect(File(before).existsSync(), isFalse, reason: 'swapped, not kept');
      c.dispose();
    });

    test('Discard drops the take and the render lands nowhere', () async {
      final c = await held();
      await slowRenders();
      await startRerender(c);
      c.discard();
      expect(c.idle, isTrue);
      gate.complete();
      await Future<void>.delayed(const Duration(milliseconds: 50));
      expect(c.idle, isTrue, reason: 'the late render brings nothing back');
      expect(c.processedPath, isNull);
      expect(dir.listSync(), isEmpty, reason: 'no file left behind');
      c.dispose();
    });

    test('Re-record starts a new take at once', () async {
      final c = await held();
      await slowRenders();
      await startRerender(c);
      await c.start();
      expect(c.recording, isTrue);
      expect(c.rendering, isFalse);
      gate.complete();
      await Future<void>.delayed(const Duration(milliseconds: 50));
      expect(c.recording, isTrue, reason: 'the old render leaves it alone');
      expect(c.reviewing, isFalse);
      await c.finish();
      c.dispose();
    });
  });
}
