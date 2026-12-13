// Reviewer proof (v2-ui): a settings change that lands while a re-render is
// running is never rendered, so "Play processed" plays stale settings.
import 'dart:async';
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

  test('a change during a running render is rendered once it finishes',
      () async {
    final dir = Directory.systemTemp.createTempSync('rv_mictest_');
    addTearDown(() => dir.deleteSync(recursive: true));
    MicTestController.tempDir = () => dir.path;
    final mic = FakeMic([], closeDelay: Duration.zero);
    micPcmBackendFactory = () => mic;
    debugOverlayMic = overlayMicOn(FakeMic([]), resumeDelay: Duration.zero);
    addTearDown(() {
      MicTestController.render = renderVoiceTake;
      micPcmBackendFactory = MicPcmBackend.forPlatform;
    });

    var current = VoiceChainSettings.defaults;
    final renders = <VoiceChainSettings>[];
    Completer<void>? gate;
    MicTestController.render = (inPath, outPath, s) async {
      renders.add(s);
      if (gate != null) await gate.future; // a slow DPDFNet render
      File(outPath).writeAsBytesSync(File(inPath).readAsBytesSync());
      return true;
    };
    final c = MicTestController(
      inCall: () => false,
      inputDeviceId: () => null,
      deviceName: (_) => null,
      settings: () => current,
      notify: (_, _) {},
    );
    addTearDown(c.dispose);

    await c.start();
    for (var i = 0; i < 20; i++) {
      mic.feed(8000);
    }
    await Future<void>.delayed(Duration.zero);
    await c.finish();
    expect(renders.length, 1);

    // Change 1: its re-render starts and takes a while.
    gate = Completer<void>();
    current = VoiceChainSettings.natural;
    c.settingsChanged();
    await Future<void>.delayed(const Duration(milliseconds: 450));
    expect(c.rendering, isTrue);

    // Change 2 lands while that render runs.
    current = VoiceChainSettings.broadcast;
    c.settingsChanged();
    await Future<void>.delayed(const Duration(milliseconds: 450));
    gate.complete();
    await Future<void>.delayed(const Duration(milliseconds: 900));

    expect(renders.last.preset, VoicePreset.broadcast,
        reason: 'the held take must end up rendered with the settings shown');
  });
}
