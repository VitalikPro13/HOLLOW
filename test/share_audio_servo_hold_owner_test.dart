import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/audio_route.dart';
import 'package:hollow/src/core/services/share_audio_level.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/test_app.dart';

/// While we SEND a share with audio, the mic's Voice Enhancement servo is
/// held (`setCaptureServoHold`), else speaker bleed re-trims the mic to the
/// music. The voice channel and a DM call each hold it for their own share and
/// let go only of their own: a DM ring that ended while we shared in a room
/// (declined, missed, answered elsewhere) released the room's hold, and a
/// room's late teardown released a DM share's (#185 review).
///
/// Drives the real `CallNotifier` and `VoiceChannelNotifier` teardowns and
/// reads the flag the native side was last given.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const webrtcMethod = MethodChannel('FlutterWebRTC.Method');
  final pushed = <bool>[];

  setUpAll(() {
    RustLib.initMock(api: _Api());
    SoundService.enabled = false;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
          const MethodChannel('FlutterWebRTC.Event'),
          (_) async => null,
        );
  });

  setUp(() {
    ShareAudioLevel.debugReset();
    pushed.clear();
    CallNotifier.debugMobileOverride = true;
    VoiceChannelNotifier.debugMobileOverride = true;
    AudioRoutes.debugSupportedOverride = true;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtcMethod, (call) async {
          if (call.method == 'getSources') return {'sources': const []};
          if (call.method == 'setCaptureServoHold') {
            pushed.add((call.arguments as Map)['hold'] as bool);
          }
          return null;
        });
  });

  tearDown(() {
    ShareAudioLevel.debugReset();
    CallNotifier.debugMobileOverride = null;
    VoiceChannelNotifier.debugMobileOverride = null;
    AudioRoutes.debugSupportedOverride = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtcMethod, null);
  });

  ({CallNotifier call, VoiceChannelNotifier vc}) rig() {
    final dc = _Dc();
    final c = ProviderContainer(
      overrides: hollowTestOverrides(
        extra: [
          voiceChannelProvider.overrideWith(_Room.new),
          webRtcProvider.overrideWith(() => dc),
        ],
      ),
    );
    addTearDown(c.dispose);
    final vc = c.read(voiceChannelProvider.notifier)..debugAdoptCall(_Mesh());
    return (call: c.read(callProvider.notifier), vc: vc);
  }

  Future<void> ringEnds(CallNotifier call, String id) async {
    await call.handleCallSignal('caller', 'invite', '{"call_id":"$id"}');
    expect(call.state.status, CallStatus.ringing);
    await call.handleCallSignal('caller', 'end', id);
    await pumpEventQueue(times: 20);
    expect(call.state.status, CallStatus.idle);
  }

  Future<void> leaveRoom(VoiceChannelNotifier vc) async {
    await vc.leaveChannel();
    await pumpEventQueue(times: 50);
  }

  Future<void> expectHeld(bool held, String reason) async {
    await pumpEventQueue();
    expect(ShareAudioLevel.debugSendingHold, held, reason: reason);
    expect(pushed, isNotEmpty);
    expect(pushed.last, held, reason: 'native flag: $reason');
  }

  test('a DM ring that ends keeps the room share\'s hold', () async {
    final r = rig();
    ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.voiceChannel, true);
    await expectHeld(true, 'the room share holds the servo');

    await ringEnds(r.call, 'ring1');
    await expectHeld(
      true,
      'the ring\'s teardown released the room share\'s hold',
    );
  });

  test('leaving the room keeps a DM share\'s hold', () async {
    final r = rig();
    ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.dmCall, true);

    await leaveRoom(r.vc);
    await expectHeld(
      true,
      'the room\'s teardown released the DM share\'s hold',
    );
  });

  test('both held: the room goes first, then the call', () async {
    final r = rig();
    ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.voiceChannel, true);
    ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.dmCall, true);

    await leaveRoom(r.vc);
    await expectHeld(true, 'the DM share still sends with audio');
    await ringEnds(r.call, 'ring2');
    await expectHeld(false, 'nothing sends share audio any more');
  });

  test('both held: the call goes first, then the room', () async {
    final r = rig();
    ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.dmCall, true);
    ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.voiceChannel, true);

    await ringEnds(r.call, 'ring3');
    await expectHeld(true, 'the room share still sends with audio');
    await leaveRoom(r.vc);
    await expectHeld(false, 'nothing sends share audio any more');
  });
}

class _Room extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
    currentServerId: 'srv',
    currentChannelId: 'vc',
    currentChannelName: 'room',
  );
}

class _Dc extends WebRtcNotifier {
  final _rtc = WebRtcService(localPeerId: 'me-device', iceServers: const {});
  @override
  WebRtcService get service => _rtc;
}

class _Mesh extends VoiceChannelService {
  _Mesh() : super(localPeerId: 'me', iceServers: const {});

  @override
  Future<void> closeAll() async {}
}

class _Api implements RustLibApi {
  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => 'me-device';

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
      ? Future<void>.value()
      : super.noSuchMethod(invocation);
}
