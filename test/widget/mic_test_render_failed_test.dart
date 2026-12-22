// The microphone test says so on its own panel when the offline render fails,
// after a settings change too: the render had no Mac half from 0.15.1 on, and a
// failed re-render left "Play processed" off with nothing to say why.
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/mic_level_capture.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/voice/voice_chain_settings.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/settings/voice_mic_test.dart';

import '../helpers/fake_mic.dart';

const _works = 'Processed is what others hear in a call.';
const _failed = 'Voice processing failed. Only the raw recording is available.';

class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Future<void>.value();
}

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));

  testWidgets('a failed render is said on the panel until one works',
      (tester) async {
    final dir = Directory.systemTemp.createTempSync('mic_render_failed_');
    addTearDown(() => dir.deleteSync(recursive: true));
    MicTestController.tempDir = () => dir.path;
    final mic = FakeMic([], closeDelay: Duration.zero);
    micPcmBackendFactory = () => mic;
    debugOverlayMic = overlayMicOn(FakeMic([]), resumeDelay: Duration.zero);
    var fails = true;
    MicTestController.render = (inPath, outPath, s) async {
      if (fails) throw Exception('no render on this platform');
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
    await tester.pumpWidget(MaterialApp(
      theme: HollowThemeData.dark(),
      home: Scaffold(body: MicTestPanel(controller: c)),
    ));

    bool playable(String label) =>
        tester
            .widget<HollowButton>(find.ancestor(
                of: find.text(label), matching: find.byType(HollowButton)))
            .onPressed !=
        null;
    Future<void> change(VoiceChainSettings s) async {
      current = s;
      c.settingsChanged();
      await tester.pump(const Duration(milliseconds: 450));
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 30)));
      await tester.pump();
    }

    await tester.runAsync(() async {
      await c.start();
      for (var i = 0; i < 20; i++) {
        mic.feed(8000);
      }
      await Future<void>.delayed(Duration.zero);
      await c.finish();
    });
    await tester.pump();
    expect(find.text(_failed), findsOneWidget);
    expect(find.text(_works), findsNothing);
    expect(playable('Play processed'), isFalse);
    expect(playable('Play raw'), isTrue);

    fails = false;
    await change(VoiceChainSettings.natural);
    expect(find.text(_works), findsOneWidget);
    expect(playable('Play processed'), isTrue);

    fails = true;
    await change(VoiceChainSettings.defaults);
    expect(find.text(_failed), findsOneWidget,
        reason: 'a re-render that fails after a settings change is said too');
    expect(playable('Play processed'), isFalse);

    await tester.pumpWidget(const SizedBox());
    c.dispose();
  });
}
