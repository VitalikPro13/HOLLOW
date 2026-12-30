import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/camera_blur_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/status_provider.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/call_stage_data.dart';
import 'package:hollow/src/ui/mobile/mobile_call_chrome.dart';
import 'package:hollow/src/ui/mobile/mobile_call_video_view.dart';
import 'package:hollow/src/ui/settings/audio_section.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

import 'fake_jsep.dart';
import 'test_app.dart';
import 'test_data.dart';
import 'vc_pair.dart';

/// The surfaces that show the background blur (#31), over the fake native side
/// of `vc_pair.dart`.
const blurShotKey = Key('shot');
const blurNavKey = GlobalObjectKey<NavigatorState>('nav');

/// Saved settings, and whether the store takes a new one.
class BlurApi implements RustLibApi {
  final rows = <String, String>{};
  bool failing = false;

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      rows[key];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    if (failing) throw StateError('Message store is not open');
    rows[key] = value;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<Null>.value()
          : super.noSuchMethod(invocation);
}

void mockCameraWithBlur() {
  mockNativeMic();
  cameraSources = [
    {
      'kind': 'videoinput',
      'deviceId': 'cam-1',
      'label': 'Logitech BRIO',
      'groupId': '',
    }
  ];
  final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  for (final name in ['FlutterWebRTC.Event', 'win32audio']) {
    m.setMockMethodCallHandler(MethodChannel(name), (_) async => null);
  }
}

/// A renderer that has shown a picture of this size.
Future<RTCVideoRenderer> pictureOf(WidgetTester tester, double w, double h) async {
  final r = RTCVideoRenderer();
  await tester.runAsync(() async {
    await r.initialize();
    r.srcObject = FakeJsepStream('cam');
    await Future<void>.delayed(const Duration(milliseconds: 5));
  });
  r.value = RTCVideoValue(width: w, height: h, renderVideo: true);
  return r;
}

Future<ProviderContainer> pumpBlurScreen(
  WidgetTester tester,
  Widget screen, {
  required TargetPlatform on,
  required Size size,
  bool light = false,
  double textScale = 1,
  CallNotifier Function()? call,
}) async {
  debugDefaultTargetPlatformOverride = on;
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  final container = ProviderContainer(overrides: [
    ...hollowTestOverrides(),
    callProvider.overrideWith(call ?? IdleCall.new),
    ringtonePathProvider.overrideWith(_NoRingtone.new),
    statusProvider.overrideWith(_QuietStatus.new),
  ]);
  addTearDown(container.dispose);
  await tester.pumpWidget(UncontrolledProviderScope(
    container: container,
    child: RepaintBoundary(
      key: blurShotKey,
      child: MaterialApp(
        navigatorKey: blurNavKey,
        debugShowCheckedModeBanner: false,
        theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
        builder: (context, child) => MediaQuery(
          data: MediaQuery.of(context)
              .copyWith(textScaler: TextScaler.linear(textScale)),
          child: child!,
        ),
        home: screen,
      ),
    ),
  ));
  await settleBlur(tester);
  return container;
}

/// Frames without waiting for a spinner to stop.
Future<void> settleBlur(WidgetTester tester) async {
  for (var i = 0; i < 8; i++) {
    await tester.pump(const Duration(milliseconds: 100));
  }
}

Widget audioSettings({required bool phone}) {
  debugAudioVideoOnPhone = phone;
  return Scaffold(
    body: SettingsDensity(
      touch: phone,
      child: Align(
        alignment: Alignment.topCenter,
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 720),
          child: SettingsScrollView(
            padding: EdgeInsets.all(phone ? HollowSpacing.lg : HollowSpacing.xl),
            page: const AudioVideoSettingsView(),
          ),
        ),
      ),
    ),
  );
}

Widget callBar() => Scaffold(
      body: Align(
        alignment: Alignment.bottomCenter,
        child: Padding(
          padding: const EdgeInsets.all(HollowSpacing.lg),
          child: CallStageBar(
            model: CallBarModel(
              startedAt: DateTime.now(),
              muted: false,
              deafened: false,
              onMute: () {},
              onDeafen: () {},
              cameraOn: true,
              onCamera: () {},
              sharing: false,
              onShare: () {},
              layout: null,
              onLayout: null,
              fullscreen: false,
              onFullscreen: () {},
              leaveLabel: 'Leave the call',
              onLeave: () {},
            ),
          ),
        ),
      ),
    );

Widget phoneCall() => const MobileCallScreen(peerId: kFriendPeerId1);

final _silent = Provider((_) => false);

CallPerson person(String id, String name,
        {bool self = false, RTCVideoRenderer? camera}) =>
    CallPerson(
      id: id,
      master: id,
      isSelf: self,
      name: name,
      speaking: _silent,
      cameraOn: camera != null,
      camera: camera,
      mirror: self,
    );

Widget phoneRoom(RTCVideoRenderer mine, RTCVideoRenderer theirs) => Scaffold(
      body: SafeArea(
        child: Padding(
          padding: const EdgeInsets.all(HollowSpacing.lg),
          child: MobileRoomGrid(people: [
            person('me', 'You', self: true, camera: mine),
            person(kFriendPeerId1, 'Mira', camera: theirs),
            person(kFriendPeerId2, 'Jonas'),
          ]),
        ),
      ),
    );

class IdleCall extends CallNotifier {
  @override
  CallState build() => const CallState();
}

class VideoCall extends CallNotifier {
  VideoCall(this._voice, {this.peerCamera = true});
  final VoiceService _voice;
  final bool peerCamera;

  @override
  VoiceService get voiceService => _voice;

  @override
  CallState build() => CallState(
        status: CallStatus.active,
        peerId: kFriendPeerId1,
        callId: 'c1',
        direction: CallDirection.outgoing,
        startedAt: DateTime.now(),
        isVideoCall: true,
        isVideoEnabled: true,
        remoteVideoEnabled: peerCamera,
      );
}

class FakeVoice extends Fake implements VoiceService {
  FakeVoice(this.localRenderer, this.remoteRenderer);

  @override
  final RTCVideoRenderer localRenderer;

  @override
  final RTCVideoRenderer remoteRenderer;
}

/// A call whose camera opens only without blur.
class RefusedCall extends VideoCall {
  RefusedCall() : super(_NoVoice());
  final asked = <bool>[];
  late ProviderContainer container;

  @override
  CallState build() {
    container = ref.container;
    return const CallState(status: CallStatus.active, callId: 'c1');
  }

  /// Held here, a press is still being answered.
  Completer<void>? gate;

  void hangUp() => state = const CallState();

  @override
  Future<void> setVideo(bool on, {bool withoutBlur = false}) async {
    await gate?.future;
    final blur =
        !withoutBlur && await ref.read(cameraBlurProvider.future);
    asked.add(blur);
    if (blur) {
      ref.read(cameraBlurNewsProvider.notifier)
          .tell(CameraBlurProblem.notStarted);
    } else {
      state = state.copyWith(isVideoEnabled: true);
    }
  }
}

class _NoVoice extends Fake implements FakeVoice {}

class _QuietStatus extends StatusNotifier {
  @override
  StatusState build() => const StatusState();
}

class _NoRingtone extends RingtonePathNotifier {
  @override
  Future<String?> build() async => null;
}

/// Stands in for the call that runs a camera: shows [now], and takes a press as
/// the service does, unanswered until the next [showLive].
void showLive(ProviderContainer c, CameraBlurLive? now) {
  if (!_owned.contains(c)) {
    _owned.add(c);
    c.listen(cameraBlurPressProvider, (_, press) {
      final live = c.read(cameraBlurLiveProvider);
      if (press == null || live == null) return;
      c.read(cameraBlurLiveProvider.notifier).show(
          'call',
          CameraBlurLive(
              on: live.on, working: live.on != press.on, wanted: press.on));
    });
  }
  c.read(cameraBlurLiveProvider.notifier).show('call', now);
}

final _owned = <ProviderContainer>{};

/// The saved choice as the screens hold it now.
bool? blurChoice(ProviderContainer c) => c.read(cameraBlurProvider).valueOrNull;
