/// #172: our live share moves to another screen or window without ending.
/// The share keeps its session, origin, legs and frame cryptors, so watchers
/// keep watching with no new prompt and no new offer; only the capture under
/// it changes, every leg (direct and forwarder ingest) carries the new one
/// before the old one stops, and the ONE share-audio capture (#135) is started
/// again for the new source.
library;

import 'dart:async';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart'
    show MediaStream, MediaStreamTrack;
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/share_sframe.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() {
    RustLib.initMock(api: api);
    SoundService.enabled = false;
  });
  late List<String> events;
  setUp(() {
    events = [];
    api.offers.clear();
    ShareCapture.ownShares.debugReset();
  });
  tearDown(() {
    ShareCapture.debugOpen = null;
    ShareCapture.ownShares.debugReset();
  });

  Future<_Rig> sharing({
    Map<String, ScreenShareService> direct = const {},
    Map<String, ScreenShareService> ingests = const {},
    bool shareAudio = true,
  }) async {
    final dc = _Dc();
    final c = ProviderContainer(overrides: [
      voiceChannelProvider.overrideWith(_SharingRoom.new),
      webRtcProvider.overrideWith(() => dc),
    ]);
    addTearDown(c.dispose);
    final vc = c.read(voiceChannelProvider.notifier);
    addTearDown(vc.stopScreenShare);
    final audio = _Audio(events);
    vc.debugShareAudioStarter = audio.start;
    final mesh = await _keyedMesh(events);
    final first = _Capture('screen-1', events);
    vc.debugAdoptCall(mesh,
        captureStream: first, forwarderIngests: ingests);
    vc.debugAdoptShare(
        originPeer: 'me-device', shareAudio: shareAudio, outgoingShares: direct);
    if (shareAudio) await vc.debugStartShareAudio();
    return _Rig(vc, audio, first, mesh);
  }

  test('every leg takes the new capture, nothing is offered or closed',
      () async {
    final a = _Leg(events), b = _Leg(events), ingest = _Leg(events);
    final r = await sharing(
        direct: {'v1': a, 'v2': b}, ingests: {'fwd-vps': ingest});
    expect(ShareCapture.ownShares.trackOf(ShareOwner.room), 'screen-1');
    final next = _Capture('window-7', events);
    ShareCapture.debugOpen = () async => next;

    final moved =
        await r.vc.switchScreenShareSource('7', windowHwnd: 7);

    expect(moved, isTrue);
    for (final leg in [a, b, ingest]) {
      expect(leg.moves, [next], reason: 'the same leg carries the new source');
      expect(leg.closes, 0);
    }
    expect(r.vc.debugDirectLeg('v1'), same(a));
    expect(api.offers, isEmpty, reason: 'no new offer, no new consent');
    expect(r.vc.state.isScreenSharing, isTrue);
    expect(ShareCapture.ownShares.trackOf(ShareOwner.room), 'window-7',
        reason: 'a recording of the share follows it');
    expect(r.first.stopped, isTrue, reason: 'the old capture ends');
    expect(events.indexOf('stop screen-1'),
        greaterThan(events.lastIndexOf('move window-7')),
        reason: 'only after every leg carries the new one');
  });

  test('a direct leg that cannot take the new source is offered again from it',
      () async {
    final a = _Leg(events)..moveFails = () => false;
    final r = await sharing(direct: {'v1': a});
    final rebuilt = _Leg(events);
    r.vc.debugDirectLegFactory = () => rebuilt;
    final next = _Capture('window-7', events);
    ShareCapture.debugOpen = () async => next;

    expect(await r.vc.switchScreenShareSource('7', windowHwnd: 7), isTrue);
    expect(a.closes, 1);
    expect(r.vc.debugDirectLeg('v1'), same(rebuilt));
    expect(rebuilt.offeredFrom, same(next),
        reason: 'never left on the capture that stopped, nor above its cap');
    expect(api.offers, ['v1']);
    expect(events.indexOf('stop screen-1'),
        greaterThan(events.indexOf('move refused')));
  });

  test('a forwarder ingest that cannot take the new source is closed',
      () async {
    final ingest = _Leg(events)
      ..moveFails = () => throw StateError('replaceTrack failed');
    final r = await sharing(ingests: {'fwd-vps': ingest});
    ShareCapture.debugOpen = () async => _Capture('window-7', events);

    expect(await r.vc.switchScreenShareSource('7', windowHwnd: 7), isTrue);
    expect(ingest.closes, 1, reason: 'left sending the stopped capture');
  });

  test('an ingest offered again from the new source leaves a direct leg to '
      'the same member sealed', () async {
    final ingest = _Leg(events)..moveFails = () => false;
    final r = await sharing(
        direct: {'f1': _Leg(events)}, ingests: {'f1': ingest});
    r.vc.debugIngestLegFactory = () => _Leg(events);
    final fc = r.mesh.frameCryptor!;
    final factory = fc.factory as FakeFrameCryptorFactory;
    final toDirect = FakeRtpSender('screen-1');
    final toOldIngest = FakeRtpSender('screen-1');
    await fc.enableForSender('screen:f1', toDirect, kind: 'screen_video');
    await fc.enableForSender(ingestCryptorName('f1', 1), toOldIngest,
        kind: 'screen_video');
    ShareCapture.debugOpen = () async => _Capture('window-7', events);

    expect(await r.vc.switchScreenShareSource('7', windowHwnd: 7), isTrue);
    expect(ingest.closes, 1);
    expect(factory.seals(toOldIngest), isFalse,
        reason: 'the closed ingest keeps no cryptor');
    expect(factory.seals(toDirect), isTrue,
        reason: 'the ingest drop took the direct leg\'s cryptor with it');
  });

  test('the share audio is captured again for the new source', () async {
    final r = await sharing(direct: {'v1': _Leg(events)});
    final old = r.audio.current;
    ShareCapture.debugOpen = () async => _Capture('window-7', events);

    await r.vc.switchScreenShareSource('7', windowHwnd: 7);

    expect(old.stopped, isTrue);
    expect(r.audio.started, 2, reason: 'one new capture, never two at once');
    expect(r.audio.running.length, 1);
    expect(events.indexOf('audio stop 1'),
        lessThan(events.indexOf('audio start 2')));
  });

  test('to a whole screen the voice redirect arms before the new capture, '
      'away from it the capture stops before the disarm', () async {
    final r = await sharing(direct: {'v1': _Leg(events)});
    r.vc.debugArmEveryShare = true;
    ShareCapture.debugOpen = () async => _Capture('window-7', events);
    await r.vc.switchScreenShareSource('7', windowHwnd: 7);
    expect(r.mesh.arms, 0, reason: 'a window share needs no redirect');

    ShareCapture.debugOpen = () async => _Capture('screen-2', events);
    await r.vc.switchScreenShareSource('2');
    expect(r.mesh.arms, 1);
    expect(events.indexOf('redirect arm'),
        lessThan(events.indexOf('audio start 3')));

    ShareCapture.debugOpen = () async => _Capture('window-9', events);
    await r.vc.switchScreenShareSource('9', windowHwnd: 9);
    expect(r.mesh.disarms, 1);
    expect(events.indexOf('audio stop 3'),
        lessThan(events.indexOf('redirect disarm')),
        reason: 'stop the capture first, then disarm');
  });

  test('a cancelled or failed pick leaves the share as it was', () async {
    final a = _Leg(events);
    final r = await sharing(direct: {'v1': a});
    ShareCapture.debugOpen = () async => throw StateError('portal cancelled');

    expect(await r.vc.switchScreenShareSource('7', windowHwnd: 7), isFalse);
    expect(a.moves, isEmpty);
    expect(r.first.stopped, isFalse);
    expect(r.audio.started, 1);
    expect(r.vc.state.isScreenSharing, isTrue);
    expect(ShareCapture.ownShares.trackOf(ShareOwner.room), 'screen-1');
  });

  test('a share stopped while the picker was open never comes back',
      () async {
    final a = _Leg(events);
    final r = await sharing(direct: {'v1': a});
    final gate = Completer<MediaStream>();
    final next = _Capture('window-7', events);
    ShareCapture.debugOpen = () => gate.future;

    final switching = r.vc.switchScreenShareSource('7', windowHwnd: 7);
    await pumpEventQueue();
    await r.vc.stopScreenShare();
    gate.complete(next);

    expect(await switching, isFalse);
    expect(next.stopped, isTrue, reason: 'the capture it opened is closed');
    expect(a.moves, isEmpty);
    expect(r.vc.state.isScreenSharing, isFalse);
    expect(ShareCapture.ownShares.trackOf(ShareOwner.room), isNull);
  });

  test('a leg still being built when the source changes ends on the new one',
      () async {
    final old = _Leg(events);
    final r = await sharing(direct: {'v1': old});
    final rebuilt = _Leg(events, built: false)..offerGate = Completer<void>();
    r.vc.debugDirectLegFactory = () => rebuilt;
    // The trust verdict moved: our share to v1 is offered again, relayed.
    r.vc.debugRejudgeLegs();
    await pumpEventQueue();
    expect(rebuilt.offeredFrom, same(r.first));

    final next = _Capture('window-7', events);
    ShareCapture.debugOpen = () async => next;
    await r.vc.switchScreenShareSource('7', windowHwnd: 7);
    rebuilt.offerGate!.complete();
    await pumpEventQueue();

    expect(rebuilt.sending, same(next),
        reason: 'never left on the capture that just stopped');
  });
}

class _Rig {
  _Rig(this.vc, this.audio, this.first, this.mesh);
  final VoiceChannelNotifier vc;
  final _Audio audio;
  final _Capture first;
  final _Mesh mesh;
}

class _Audio {
  _Audio(this.events);
  final List<String> events;
  final all = <_Capt>[];
  int get started => all.length;
  _Capt get current => all.last;
  Iterable<_Capt> get running => all.where((c) => !c.stopped);

  Future<ShareAudioCapture?> start(void Function(Uint8List) onPacket) async {
    final capture = _Capt(this, all.length + 1, onPacket);
    all.add(capture);
    events.add('audio start ${capture.n}');
    return capture;
  }
}

class _Capt implements ShareAudioCapture {
  _Capt(this.owner, this.n, this.onPacket);
  final _Audio owner;
  final int n;
  final void Function(Uint8List) onPacket;
  bool stopped = false;

  void emit() => onPacket(Uint8List(4));

  @override
  bool get isActive => !stopped;

  @override
  Future<void> stop() async {
    stopped = true;
    owner.events.add('audio stop $n');
  }
}

class _Leg extends ScreenShareService {
  _Leg(this.events, {this.built = true})
      : super(localPeerId: 'me', iceServers: const {});
  final List<String> events;
  final moves = <MediaStream>[];
  int closes = 0;

  /// Like the real leg, a move before its peer connection exists does nothing.
  bool built;
  MediaStream? offeredFrom;

  /// A move this leg cannot make: returns false (cap refused) or throws.
  bool Function()? moveFails;
  Completer<void>? offerGate;

  @override
  Future<String> createOfferFromStream(
    MediaStream stream, {
    int maxWidth = 1920,
    int maxHeight = 1080,
    int fps = 60,
    ScreenContentProfile profile = ScreenContentProfile.motion,
    bool simulcast = false,
    MediaStreamTrack? sound,
  }) async {
    offeredFrom = stream;
    await offerGate?.future;
    built = true;
    return 'v=0';
  }

  /// The capture this leg sends from now.
  MediaStream? get sending => moves.isEmpty ? offeredFrom : moves.last;

  @override
  Future<bool> replaceCaptureStream(MediaStream stream) async {
    if (!built) return true;
    final fail = moveFails;
    if (fail != null) {
      events.add('move refused');
      return fail();
    }
    moves.add(stream);
    events.add('move ${stream.getVideoTracks().first.id}');
    return true;
  }

  @override
  Future<void> stopScreenAudioCapture() async {}

  @override
  Future<void> close() async => closes++;
}

class _Track implements MediaStreamTrack {
  _Track(this.id, this.owner);
  @override
  final String id;
  final _Capture owner;

  @override
  String get kind => 'video';

  @override
  Future<void> stop() async {
    owner.stopped = true;
    owner.events.add('stop $id');
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Capture extends MediaStream {
  _Capture(String trackId, this.events) : super('capture-$trackId', 'local') {
    track = _Track(trackId, this);
  }
  final List<String> events;
  late final _Track track;
  bool stopped = false;

  @override
  Future<void> dispose() async {}

  @override
  bool? get active => true;

  @override
  List<MediaStreamTrack> getTracks() => [track];

  @override
  List<MediaStreamTrack> getAudioTracks() => const [];

  @override
  List<MediaStreamTrack> getVideoTracks() => [track];

  @override
  Future<void> addTrack(MediaStreamTrack track, {bool addToNative = true}) =>
      throw UnimplementedError();

  @override
  Future<void> removeTrack(MediaStreamTrack track,
          {bool removeFromNative = true}) =>
      throw UnimplementedError();

  @override
  // ignore: deprecated_member_use
  Future<void> getMediaTracks() => throw UnimplementedError();
}

Future<_Mesh> _keyedMesh(List<String> events) async {
  final mesh = _Mesh(events);
  final sframe = FrameCryptorService(factory: FakeFrameCryptorFactory());
  await sframe.init();
  await sframe.rotateKey(1, Uint8List(32));
  mesh.frameCryptor = sframe;
  return mesh;
}

class _Mesh extends VoiceChannelService {
  _Mesh(this.events) : super(localPeerId: 'me', iceServers: const {});
  final List<String> events;
  int arms = 0;
  int disarms = 0;

  @override
  Future<int> startVoiceRedirect() async {
    arms++;
    events.add('redirect arm');
    return 4242;
  }

  @override
  Future<void> stopVoiceRedirect() async {
    disarms++;
    events.add('redirect disarm');
  }

  @override
  Future<void> onPeerLeftMyChannel(String peerId) async {}

  @override
  Future<void> closeAll() async {}
}

class _SharingRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
        currentServerId: 'srv',
        currentChannelId: 'vc',
        currentChannelName: 'room',
        isScreenSharing: true,
      );
}

class _Dc extends WebRtcNotifier {
  final fake = _FakeWebRtc();
  @override
  WebRtcService get service => fake;
}

class _FakeWebRtc extends WebRtcService {
  _FakeWebRtc() : super(localPeerId: 'me-device', iceServers: const {});
  final sent = <String>[];

  @override
  void sendScreenAudio(String peerId, Uint8List payload) => sent.add(peerId);

  @override
  bool hasPeerChannel(String peerId) => false;
}

class _Api implements RustLibApi {
  final offers = <String>[];

  @override
  bool crateApiNetworkPeerLegRelayOnly({
    required String localMaster,
    required String peerId,
  }) =>
      true;

  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => 'me-device';

  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) async {
    if (signalType == 'screen_offer') offers.add(peerId);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
