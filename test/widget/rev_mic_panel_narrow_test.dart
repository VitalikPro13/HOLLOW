// Reviewer probe (#203): the re-render spinner slot appears only while a
// re-render runs, so a line that just fits wraps when it appears.
import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/mic_level_capture.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/voice/voice_chain_settings.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/settings/voice_mic_test.dart';

import '../helpers/fake_mic.dart';

class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Future<void>.value();
}

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));

  testWidgets('panel height holds when a re-render starts at a tight width',
      (tester) async {
    final dir = Directory.systemTemp.createTempSync('rev203_');
    addTearDown(() => dir.deleteSync(recursive: true));
    MicTestController.tempDir = () => dir.path;
    final mic = FakeMic([], closeDelay: Duration.zero);
    micPcmBackendFactory = () => mic;
    debugOverlayMic = overlayMicOn(FakeMic([]), resumeDelay: Duration.zero);
    Completer<void>? gate;
    MicTestController.render = (inPath, outPath, s) async {
      final g = gate;
      if (g != null) await g.future;
      File(outPath).writeAsBytesSync(File(inPath).readAsBytesSync());
      return true;
    };
    addTearDown(() {
      MicTestController.render = renderVoiceTake;
      micPcmBackendFactory = MicPcmBackend.forPlatform;
    });
    var current = VoiceChainSettings.defaults;
    final c = MicTestController(
      inCall: () => false,
      inputDeviceId: () => null,
      deviceName: (_) => null,
      settings: () => current,
      notify: (_, _) {},
    );

    await tester.runAsync(() async {
      await c.start();
      for (var i = 0; i < 20; i++) {
        mic.feed(8000);
      }
      await Future<void>.delayed(Duration.zero);
      await c.finish();
    });
    expect(c.reviewing, isTrue);

    Widget host(double width) => MaterialApp(
          theme: HollowThemeData.dark(),
          home: Scaffold(
            body: Align(
              alignment: Alignment.topLeft,
              child: SizedBox(width: width, child: MicTestPanel(controller: c)),
            ),
          ),
        );

    await tester.pumpWidget(host(2000));
    final lineWidth = tester
        .getSize(find.text('Processed is what others hear in a call.'))
        .width;
    // Wide enough for the line alone, not for the line and the spinner slot.
    await tester.pumpWidget(host(lineWidth + 10));
    final before = tester.getSize(find.byType(MicTestPanel)).height;

    gate = Completer<void>();
    current = VoiceChainSettings.natural;
    c.settingsChanged();
    await tester.pump(const Duration(milliseconds: 450));
    await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 20)));
    await tester.pump();
    expect(c.rerendering, isTrue);
    final during = tester.getSize(find.byType(MicTestPanel)).height;

    gate.complete();
    await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 50)));
    await tester.pump(const Duration(seconds: 2));
    await tester.pumpWidget(const SizedBox());
    c.dispose();
    expect(during, before, reason: 'the panel grew when the re-render began');
  });
}
