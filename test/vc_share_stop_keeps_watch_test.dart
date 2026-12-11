import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart'
    show MediaStream, MediaStreamTrack;
import 'package:hollow/src/core/providers/forwarder_info_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';

/// Issue #194. Two people in a voice room share their screens and watch each
/// other's. One of them stopping THEIR share froze the other share for them:
/// the sharer they watched tore down its leg to them (a share ending was
/// handled like the person leaving), and the one who stopped dropped the
/// decryptor of the share they still watched (share cryptors were dropped in
/// both directions under one `screen:<peer>` name).
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() {
    RustLib.initMock(api: api);
    SoundService.enabled = false;
  });
  setUp(api.fwdSignals.clear);

  /// We share to bob over [toBob] (bob watches us) and watch bob's share
  /// over [fromBob]. Both legs carry their SFrame cryptors under 'screen:bob'.
  Future<_Rig> bothSharing() async {
    final factory = FakeFrameCryptorFactory();
    final sframe = FrameCryptorService(factory: factory);
    await sframe.init();
    await sframe.rotateKey(1, Uint8List(32));
    final mesh = _Mesh()..frameCryptor = sframe;
    final c = ProviderContainer(
      overrides: [
        voiceChannelProvider.overrideWith(_BothSharingRoom.new),
        webRtcProvider.overrideWith(_Dc.new),
        forwarderInfoProvider.overrideWith(_NoVps.new),
      ],
    );
    addTearDown(c.dispose);
    final vc = c.read(voiceChannelProvider.notifier);
    addTearDown(vc.stopScreenShare);
    final toBob = _Leg();
    final fromBob = _Leg();
    vc.debugAdoptCall(
      mesh,
      incomingShares: {'bob': fromBob},
      audioConnected: {'bob'},
      captureStream: _Capture(),
    );
    vc.debugAdoptShare(
      originPeer: 'me-device',
      shareAudio: true,
      outgoingShares: {'bob': toBob},
    );
    // Bob asked for our share (the leg is up; a re-sent watch is a cap check).
    await vc.handleSignal(
        'bob', 'screen_watch', jsonEncode({'want': true}), 'srv', 'vc');
    final tx = FakeRtpSender('share-to-bob');
    final rx = FakeRtpReceiver('share-from-bob');
    await sframe.enableForSender('screen:bob', tx, kind: 'screen_video');
    await sframe.enableForReceiver('screen:bob', rx, kind: 'screen_video');
    return _Rig(vc, factory, toBob, fromBob, tx, rx);
  }

  test('bob ending his own share leaves our share to him running', () async {
    final r = await bothSharing();
    expect(r.vc.shareAudioTargets, {'bob'});

    await r.vc.handleSignal('bob', 'screen_state',
        jsonEncode({'enabled': false}), 'srv', 'vc');
    await pumpEventQueue();

    expect(r.toBob.closes, 0,
        reason: 'bob still watches our share; only his own share ended');
    expect(r.vc.debugDirectLeg('bob'), same(r.toBob));
    expect(r.vc.shareAudioTargets, {'bob'},
        reason: 'his watch of our share keeps its audio');
    expect(r.factory.seals(r.tx), isTrue,
        reason: 'our share to bob stays encrypted');
    expect(r.fromBob.closes, 1, reason: 'his share is over for us');
    expect(r.factory.opens(r.rx), isFalse);
    expect(r.vc.state.watchingScreenShares, isEmpty);
  });

  test('ending our own share keeps decrypting the share we watch', () async {
    final r = await bothSharing();

    await r.vc.stopScreenShare();

    expect(r.toBob.closes, 1);
    expect(r.factory.seals(r.tx), isFalse);
    expect(r.fromBob.closes, 0);
    expect(r.factory.opens(r.rx), isTrue,
        reason: "bob's frames are still encrypted to us");
    expect(r.vc.state.watchingScreenShares, {'bob'});
  });

  test('stopping our watch of bob keeps encrypting our share to him',
      () async {
    final r = await bothSharing();

    await r.vc.stopWatchingScreenShare('bob');

    expect(r.fromBob.closes, 1);
    expect(r.factory.opens(r.rx), isFalse);
    expect(r.toBob.closes, 0);
    expect(r.factory.seals(r.tx), isTrue,
        reason: 'bob still watches our share and decrypts it');
  });

  // The reporter's log: their share had no watcher; the share they watched
  // came through the relay's forwarder, and its picture stopped 3 s after
  // they stopped sharing. The sharer had taken them off its forwarder branch.
  test('bob ending his own share keeps him on our forwarder branch', () async {
    final c = ProviderContainer(overrides: [
      voiceChannelProvider.overrideWith(_SharingToBobRoom.new),
      webRtcProvider.overrideWith(_Dc.new),
      forwarderInfoProvider.overrideWith(_Vps.new),
    ]);
    addTearDown(c.dispose);
    final vc = c.read(voiceChannelProvider.notifier);
    addTearDown(vc.stopScreenShare);
    final factory = FakeFrameCryptorFactory();
    final sframe = FrameCryptorService(factory: factory);
    await sframe.init();
    await sframe.rotateKey(1, Uint8List(32));
    vc.debugAdoptCall(_Mesh()..frameCryptor = sframe,
        captureStream: _Capture());
    vc.debugAdoptShare(originPeer: 'me-device', shareAudio: true);
    // Bob is no friend: his watch rides the relay's forwarder.
    await vc.handleSignal(
        'bob',
        'screen_watch',
        jsonEncode({'want': true, 'route': 'relay', 'relay_with': const []}),
        'srv',
        'vc');
    expect(vc.shareAudioTargets, {'bob'}, reason: 'bob rides the branch');
    api.fwdSignals.clear();

    await vc.handleSignal('bob', 'screen_state',
        jsonEncode({'enabled': false}), 'srv', 'vc');
    await pumpEventQueue();

    expect(api.fwdSignals, isEmpty,
        reason: 'nothing tells the forwarder to stop serving bob our share');
    expect(vc.shareAudioTargets, {'bob'});
  });

  // Our own share never fills the full screen, so it taking focus closed the
  // full screen while another share we watch could have filled it.
  test('a focused share that ends hands focus to another we watch', () async {
    final c = ProviderContainer(overrides: [
      voiceChannelProvider.overrideWith(_TwoWatchedRoom.new),
      webRtcProvider.overrideWith(_Dc.new),
      forwarderInfoProvider.overrideWith(_NoVps.new),
    ]);
    addTearDown(c.dispose);
    final vc = c.read(voiceChannelProvider.notifier);
    await vc.handleSignal('mira', 'screen_state',
        jsonEncode({'enabled': false}), 'srv', 'vc');
    await pumpEventQueue();
    expect(c.read(voiceChannelProvider).focusedScreenSharePeerId, 'kai');

    await vc.handleSignal('kai', 'screen_state',
        jsonEncode({'enabled': false}), 'srv', 'vc');
    await pumpEventQueue();
    final s = c.read(voiceChannelProvider);
    expect(s.focusedScreenSharePeerId, isNotNull,
        reason: 'with nothing else watched, our own share takes it');
    expect(s.focusedScreenSharePeerId, isNot('kai'));
  });
}

class _TwoWatchedRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
        currentServerId: 'srv',
        currentChannelId: 'vc',
        currentChannelName: 'room',
        isScreenSharing: true,
        peerScreenSharing: {'mira': true, 'kai': true},
        watchingScreenShares: {'mira', 'kai'},
        focusedScreenSharePeerId: 'mira',
        focusedSourceType: 'screen',
      );
}

class _Rig {
  _Rig(this.vc, this.factory, this.toBob, this.fromBob, this.tx, this.rx);
  final VoiceChannelNotifier vc;
  final FakeFrameCryptorFactory factory;
  final _Leg toBob;
  final _Leg fromBob;
  final FakeRtpSender tx;
  final FakeRtpReceiver rx;
}

class _BothSharingRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
        currentServerId: 'srv',
        currentChannelId: 'vc',
        currentChannelName: 'room',
        isScreenSharing: true,
        peerScreenSharing: {'bob': true},
        watchingScreenShares: {'bob'},
      );
}

class _SharingToBobRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
        currentServerId: 'srv',
        currentChannelId: 'vc',
        currentChannelName: 'room',
        isScreenSharing: true,
        peerScreenSharing: {'bob': true},
      );
}

class _Vps extends ForwarderInfoNotifier {
  @override
  ForwarderInfo build() => const ForwarderInfo(peerId: 'fwd-vps', online: true);
}

class _Api implements RustLibApi {
  /// Forwarder signals we sent, as `type:payload`.
  final fwdSignals = <String>[];

  /// Bob is a friend (direct legs) unless a test routes him through a
  /// forwarder by its watch.
  @override
  bool crateApiNetworkPeerLegRelayOnly({
    required String localMaster,
    required String peerId,
  }) =>
      false;

  @override
  Future<void> crateApiNetworkForwarderSendSignal({
    required String forwarderPeerId,
    required String signalType,
    required String payload,
  }) async =>
      fwdSignals.add('$signalType:$payload');

  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => 'me-device';

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

class _NoVps extends ForwarderInfoNotifier {
  @override
  ForwarderInfo build() => const ForwarderInfo(peerId: '', online: false);
}

class _Dc extends WebRtcNotifier {
  @override
  WebRtcService get service => _FakeWebRtc();
}

class _FakeWebRtc extends WebRtcService {
  _FakeWebRtc() : super(localPeerId: 'me-device', iceServers: const {});

  @override
  void sendScreenAudio(String peerId, Uint8List payload) {}

  @override
  bool hasPeerChannel(String peerId) => false;

  @override
  Future<void> connectToPeer(String peerId) async {}
}

class _Mesh extends VoiceChannelService {
  _Mesh() : super(localPeerId: 'me', iceServers: const {});

  @override
  Future<void> onPeerLeftMyChannel(String peerId) async {}

  @override
  Future<void> closeAll() async {}
}

class _Leg extends ScreenShareService {
  _Leg() : super(localPeerId: 'me', iceServers: const {});
  int closes = 0;

  @override
  Future<bool> updateResolutionCap(int maxWidth, int maxHeight) async => true;

  @override
  Future<void> close() async => closes++;
}

class _Capture extends MediaStream {
  _Capture() : super('capture', 'local');

  @override
  Future<void> dispose() async {}

  @override
  bool? get active => true;

  @override
  List<MediaStreamTrack> getTracks() => const [];

  @override
  List<MediaStreamTrack> getAudioTracks() => const [];

  @override
  List<MediaStreamTrack> getVideoTracks() => const [];

  @override
  Future<void> addTrack(MediaStreamTrack track, {bool addToNative = true}) =>
      throw UnimplementedError();

  @override
  Future<void> removeTrack(
    MediaStreamTrack track, {
    bool removeFromNative = true,
  }) =>
      throw UnimplementedError();

  @override
  // ignore: deprecated_member_use
  Future<void> getMediaTracks() => throw UnimplementedError();
}
