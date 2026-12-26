
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/local_meter_loopback.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'fake_blur.dart';
import 'fake_frame_cryptor.dart';
import 'fake_jsep.dart';
import 'fake_mic.dart';

/// One signal on the wire between two voice channel members.
class WireMsg {
  WireMsg(this.from, this.to, this.type, this.payload);
  final String from, to, type, payload;
  @override
  String toString() => '$from->$to $type';
}

/// The node, as far as voice signals go: every send lands in [queue] until a
/// test delivers it, so offers can be made to cross.
class WireApi implements RustLibApi {
  final queue = <WireMsg>[];
  final sent = <WireMsg>[];

  /// Who sends to whom: the other end of a two-member room.
  late String Function(String to) fromOf;

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) async {
    final m = WireMsg(fromOf(peerId), peerId, signalType, payload);
    queue.add(m);
    sent.add(m);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const webrtcChannel = MethodChannel('FlutterWebRTC.Method');

/// getCaptureLevel's `voice` map of a chain that runs (the real plugin
/// always sends one; a missing one reads as no chain, WebRTC NS on).
const kRunningVoiceChain = <String, Object>{
  'state': 'ready',
  'engine': 'dpdfnet',
  'fallback': 'none',
  'rc': 0,
  'frames': 500,
  'seen': 500,
};

/// Runs before each native capture answers (a test holds one there).
Future<void> Function()? beforeCapture;

/// Track ids native was told to stop, in order.
final stoppedTracks = <String>[];

/// Every camera opened (`open 1280x720@30 dev`) and stopped (`stop cam-0`),
/// in order.
final cameraLog = <String>[];

/// Runs before a camera opens, with what [cameraLog] says about it; throwing
/// refuses it.
Future<void> Function(String asked)? beforeCamera;

/// Runs before a renderer is made (a test holds one there).
Future<void> Function()? beforeRenderer;

/// Runs before the codec list is answered (a test looks around there).
Future<void> Function()? beforeCodecs;

/// The cameras a device list names; null = no answer.
List<Map<String, String>>? cameraSources;

/// Cameras native still runs.
Set<String> openCameras() {
  final open = <String>{};
  for (final line in cameraLog) {
    if (line.startsWith('stop ')) open.remove(line.substring(5));
    if (line.startsWith('got ')) open.add(line.substring(4));
  }
  return open;
}

/// [cameraLog] without which track each open one became.
List<String> cameraSteps() =>
    cameraLog.where((l) => !l.startsWith('got ')).toList();

String _askedCamera(Object video) {
  if (video is! Map) return 'open';
  Object? ideal(String key) => (video[key] as Map?)?['ideal'];
  final device = (video['optional'] as List?)
      ?.map((o) => (o as Map)['sourceId'])
      .whereType<String>()
      .firstOrNull;
  return 'open ${ideal('width')}x${ideal('height')}@${ideal('frameRate')}'
      '${device == null ? '' : ' $device'}'
      '${video['facingMode'] == null ? '' : ' ${video['facingMode']}'}';
}

/// Mocks the native mic (and camera) capture with fresh track ids per
/// capture; [cameraTrackId] hands every camera capture that one id, as a
/// Linux camera kept open across off and on gives addTrack the same track.
void mockNativeMic({String? cameraTrackId}) {
  var captures = 0;
  var cameras = 0;
  beforeCapture = null;
  stoppedTracks.clear();
  cameraLog.clear();
  fakeBlur = FakeBlur();
  beforeCamera = null;
  cameraSources = null;
  beforeRenderer = null;
  beforeCodecs = null;
  debugOverlayMic = overlayMicOn(FakeMic([]));
  // A remote camera's renderer: one texture, its event channel silent.
  TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
      .setMockMethodCallHandler(
          const MethodChannel('FlutterWebRTC/Texture1'), (_) async => null);
  TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
      .setMockMethodCallHandler(webrtcChannel, (call) async {
    switch (call.method) {
      case 'trackDispose':
        final id = '${(call.arguments as Map)['trackId']}';
        stoppedTracks.add(id);
        if (id.startsWith('cam-')) {
          cameraLog.add('stop $id');
          fakeBlur.closed(id);
        }
        return null;
      case 'getSources' when cameraSources != null:
        return {'sources': cameraSources};
      case 'cameraBlurSet' || 'cameraBlurStats':
        return fakeBlur.answer(call);
      case 'mediaStreamTrackSwitchCamera':
        cameraLog.add('flip');
        await fakeBlur.duringFlip?.call();
        return false;
      case 'getUserMedia':
        final constraints = (call.arguments as Map?)?['constraints'] as Map?;
        final video = constraints?['video'];
        if (video != null && video != false && constraints?['audio'] == false) {
          final asked = _askedCamera(video as Object);
          cameraLog.add(asked);
          await beforeCamera?.call(asked);
          fakeBlur.refuseOrPass(video);
          final n = cameras++;
          cameraLog.add('got ${cameraTrackId ?? 'cam-$n'}');
          return {
            'streamId': 'cam-$n',
            'audioTracks': [],
            'videoTracks': [
              {
                'id': cameraTrackId ?? 'cam-$n',
                'label': 'cam',
                'kind': 'video',
                'enabled': true,
                'settings':
                    fakeBlur.opened(cameraTrackId ?? 'cam-$n', video),
              },
            ],
          };
        }
        final n = captures++;
        await beforeCapture?.call();
        return {
          'streamId': 'mic-$n',
          'audioTracks': [
            {'id': 'mic-$n', 'label': 'mic', 'kind': 'audio', 'enabled': true},
          ],
          'videoTracks': [],
        };
      case 'frameCryptorFactoryCreateKeyProvider':
        return {'keyProviderId': 'kp'};
      case 'createVideoRenderer':
        await beforeRenderer?.call();
        return {'textureId': 1};
      case 'getRtpSenderCapabilities':
        await beforeCodecs?.call();
        return null;
      case 'getCaptureLevel':
        // The plugin always reports its chain; this one runs.
        return {'levelDb': -100.0, 'voice': kRunningVoiceChain};
      case 'setVoiceChain':
        return true;
    }
    return null;
  });
}

VoiceChannelService newMember(String id, List<FakeJsepPc> built) {
  final svc = VoiceChannelService(
    localPeerId: id,
    iceServers: const {},
    aloneMeter: AloneMeterKeeper<MediaStream, Object>(
      start: (_) async => Object(),
      stop: (_) async {},
    ),
  )..debugCryptorFactory = FakeFrameCryptorFactory();
  svc.pcFactory = (_) async {
    final pc = FakeJsepPc('$id#${built.length}');
    built.add(pc);
    return pc;
  };
  return svc;
}

/// Delivers queued signals one at a time (each handler run to its end, then
/// a beat for the heals it scheduled) until the wire stays quiet; [hold]
/// keeps matching messages queued, [drop] (asked once per message) loses one.
Future<void> pump(WireApi wire, Map<String, dynamic> members,
    {bool Function(WireMsg m)? hold,
    bool Function(WireMsg m)? drop,
    int maxSteps = 200}) async {
  var quiet = 0;
  for (var step = 0; step < maxSteps && quiet < 4; step++) {
    final i = wire.queue.indexWhere((m) => hold == null || !hold(m));
    if (i < 0) {
      quiet++;
      await Future<void>.delayed(const Duration(milliseconds: 40));
      continue;
    }
    quiet = 0;
    final m = wire.queue.removeAt(i);
    if (drop != null && drop(m)) continue;
    await (members[m.to] as dynamic)
        .handleSignal(m.from, m.type, m.payload, 'srv', 'vc');
    await Future<void>.delayed(const Duration(milliseconds: 20));
  }
}
