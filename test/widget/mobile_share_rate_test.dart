/// The phone's share button starts the share at the rate the phone's encoder
/// can hold, in a voice room and in a DM call alike.
library;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/share_frame_rate.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/mobile_call_chrome.dart';

import '../helpers/test_app.dart';

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));
  tearDown(() {
    PhoneShareRate.debugOnAndroid = null;
    PhoneShareRate.debugHardware = null;
  });

  for (final dm in [false, true]) {
    for (final hardware in [true, false]) {
      testWidgets(
          '${dm ? 'a DM call' : 'a voice room'} on a phone '
          '${hardware ? 'with' : 'without'} the hardware encoder',
          (tester) async {
        PhoneShareRate.debugOnAndroid = true;
        PhoneShareRate.debugHardware = () async => hardware;
        final asked = <int>[];
        await tester.pumpWidget(ProviderScope(
          overrides: hollowTestOverrides(extra: [
            voiceChannelProvider.overrideWith(() => _Room(asked)),
            callProvider.overrideWith(() => _Call(asked)),
          ]),
          child: MaterialApp(
            theme: HollowThemeData.dark(),
            home: Scaffold(
              body: Consumer(
                builder: (context, ref, _) => TextButton(
                  onPressed: () => toggleMobileShare(context, ref, dm: dm),
                  child: const Text('go'),
                ),
              ),
            ),
          ),
        ));
        await tester.tap(find.text('go'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Share'));
        await tester.pumpAndSettle();
        expect(asked, [hardware ? 60 : 30]);
      });
    }
  }
}

class _Room extends VoiceChannelNotifier {
  _Room(this.asked);
  final List<int> asked;
  @override
  VoiceChannelState build() => const VoiceChannelState();
  @override
  Future<void> startScreenShare(String sourceId, int width, int height, int fps,
      {bool shareAudio = false,
      int pid = 0,
      int windowHwnd = 0,
      ScreenContentProfile profile = ScreenContentProfile.motion}) async {
    asked.add(fps);
  }
}

class _Call extends CallNotifier {
  _Call(this.asked);
  final List<int> asked;
  @override
  CallState build() => const CallState();
  @override
  Future<void> startScreenShare(
      {required String sourceId,
      required int width,
      required int height,
      required int fps,
      bool shareAudio = false,
      int pid = 0,
      int windowHwnd = 0,
      ScreenContentProfile profile = ScreenContentProfile.motion}) async {
    asked.add(fps);
  }
}

class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Future<void>.value();
}
