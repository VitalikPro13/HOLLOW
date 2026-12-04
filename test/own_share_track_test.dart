/// #171: our share's track is kept PER OWNER. A DM call that only rang on
/// this device (declined, timed out, cancelled by the caller) runs
/// CallNotifier._cleanup, which writes "no DM share"; that must never end a
/// voice-room share's track, nor the recording filming it.
library;


import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/recording_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/core/services/recording_service.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

void main() {
  setUpAll(() {
    RustLib.initMock(api: _Api());
    SoundService.enabled = false;
  });
  tearDown(() {
    RecordingService.debugOverride = null;
    ShareCapture.ownShares.debugReset();
  });

  test('a DM ring declined while we share in a room keeps the share track',
      () async {
    final recorder = _FakeRecorder();
    RecordingService.debugOverride = recorder;
    final c = ProviderContainer(overrides: [
      callProvider.overrideWith(() => _Ringing(const CallState(
            status: CallStatus.ringing,
            direction: CallDirection.incoming,
            peerId: 'alice',
            callId: 'c1',
          ))),
      voiceChannelProvider.overrideWith(_InRoom.new),
      deviceLinkProvider.overrideWith(_Links.new),
      webRtcProvider.overrideWith(_NoDataChannels.new),
      audioInputDeviceProvider.overrideWith(_NoInput.new),
      audioOutputDeviceProvider.overrideWith(_NoOutput.new),
    ]);
    addTearDown(c.dispose);

    // Our voice-room share is live; we record it.
    ShareCapture.ownShares.note(ShareOwner.room, 'vc-share');
    final rec = c.read(recordingProvider.notifier)
      ..debugAnnounce = (type, {peerId, serverId}) {};
    await rec.startRecording();
    expect(recorder.starts, ['vc-share']);

    // A friend calls; we decline (same for a ring timeout or the caller
    // hanging up while it rings).
    await c.read(callProvider.notifier).rejectCall();
    await pumpEventQueue(times: 20);

    expect(ShareCapture.ownShares.trackOf(ShareOwner.room), 'vc-share',
        reason: 'the DM provider announced "no share" for a share it never owned');
    expect(c.read(recordingProvider).isMyRecording, isTrue,
        reason: 'a declined call stopped the recording of a live share');
  });
}

class _FakeRecorder extends RecordingService {
  _FakeRecorder() : super.internal();
  final starts = <String?>[];
  bool _on = false;
  @override
  bool get isRecording => _on;
  @override
  Future<void> start({
    String? renderDeviceId,
    String? captureDeviceId,
    String? videoTrackId,
  }) async {
    starts.add(videoTrackId);
    _on = true;
  }

  @override
  Future<void> followTrack(String videoTrackId) async {}
  @override
  Future<RecordingResult?> stop() async {
    _on = false;
    return null;
  }
}

class _Ringing extends CallNotifier {
  _Ringing(this.initial);
  final CallState initial;
  @override
  CallState build() => initial;
}

class _InRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => VoiceChannelState(
        currentServerId: 'srv',
        currentChannelId: 'vc',
        joinedAt: DateTime(2026, 11, 29),
        isScreenSharing: true,
        participants: const {
          'srv': {
            'vc': {'me', 'bob'}
          }
        },
      );
}

class _Links extends DeviceLinkNotifier {
  @override
  DeviceLinkState build() => const DeviceLinkState(links: {});
}

class _NoDataChannels extends WebRtcNotifier {
  @override
  WebRtcService get service => throw StateError('no data channels here');
}

class _NoInput extends AudioInputDeviceNotifier {
  @override
  Future<String?> build() async => null;
}

class _NoOutput extends AudioOutputDeviceNotifier {
  @override
  Future<String?> build() async => null;
}

class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
