import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart'
    show
        FrameCryptorState,
        MediaStream,
        MediaStreamTrack,
        RTCPeerConnection,
        RTCRtpReceiver,
        RTCRtpSender,
        RTCVideoRenderer;
import 'package:hollow/src/core/providers/forwarder_info_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/share_sframe.dart';
import 'package:hollow/src/core/services/share_sound.dart';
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
  setUp(() {
    api.fwdSignals.clear();
    api.signals.clear();
    api.heals.clear();
    VoiceChannelNotifier.oldPeerDropSettle = Duration.zero;
    VoiceChannelNotifier.shareDecryptGrace = const Duration(milliseconds: 50);
  });

  /// We share to bob over [toBob] (bob watches us) and watch bob's share
  /// over [fromBob]. Both legs carry their SFrame cryptors under 'screen:bob'.
  Future<_Rig> bothSharing({bool vps = false}) async {
    final factory = FakeFrameCryptorFactory();
    final sframe = FrameCryptorService(factory: factory);
    await sframe.init();
    await sframe.rotateKey(1, Uint8List(32));
    final mesh = _Mesh()..frameCryptor = sframe;
    final c = ProviderContainer(
      overrides: [
        voiceChannelProvider.overrideWith(_BothSharingRoom.new),
        webRtcProvider.overrideWith(_Dc.new),
        forwarderInfoProvider.overrideWith(vps ? _Vps.new : _NoVps.new),
      ],
    );
    addTearDown(c.dispose);
    final vc = c.read(voiceChannelProvider.notifier);
    addTearDown(vc.stopScreenShare);
    vc.debugDirectLegFactory = _Leg.new;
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
    return _Rig(vc, factory, sframe, toBob, fromBob, tx, rx);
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
    // Built, or bob goes back to a direct leg.
    vc.debugIngestLegFactory = _IngestLeg.new;
    vc.debugAdoptCall(_Mesh()..frameCryptor = sframe,
        captureStream: _Capture());
    vc.debugAdoptShare(originPeer: 'me-device', shareAudio: true);
    // Bob is no friend: his watch rides the relay's forwarder.
    await vc.handleSignal(
        'bob',
        'screen_watch',
        jsonEncode({'want': true, 'route': 'relay'}),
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

  // A 0.15.0 peer drops `screen:<us>` BOTH ways whenever it closes either leg,
  // and its SDPs carry no share mark (s=hollow-share-sframe1).
  const oldSdp = 'v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n';
  final newSdp = markShareSframe(oldSdp);

  group('beside a 0.15.0 peer', () {
    test('our share leg to a 0.15.0 viewer is offered again once it stops '
        'its own share', () async {
      final r = await bothSharing();
      r.vc.debugHeardShareSdp('bob', oldSdp);
      api.signals.clear();

      await r.vc.handleSignal('bob', 'screen_state',
          jsonEncode({'enabled': false}), 'srv', 'vc');
      await pumpEventQueue();

      expect(r.toBob.closes, 1, reason: 'its decryptor of our share is gone');
      expect(r.vc.debugDirectLeg('bob'), isNot(same(r.toBob)));
      final offer = api.signals.singleWhere((s) => s.type == 'screen_offer');
      expect(offer.peer, 'bob');
      expect(sdpMarksShareSframe(offer.payload['sdp'] as String), isTrue,
          reason: 'what we send names the rule we follow');
    });

    test('a viewer that names the mark keeps its leg', () async {
      final r = await bothSharing();
      r.vc.debugHeardShareSdp('bob', newSdp);
      await r.vc.handleSignal('bob', 'screen_state',
          jsonEncode({'enabled': false}), 'srv', 'vc');
      await pumpEventQueue();
      expect(r.toBob.closes, 0);
      expect(api.signals.where((s) => s.type == 'screen_offer'), isEmpty);
    });

    test("a 0.15.0 viewer leaving our share makes us watch its share again",
        () async {
      final r = await bothSharing();
      r.vc.debugHeardShareSdp('bob', oldSdp);
      api.signals.clear();

      await r.vc.handleSignal(
          'bob', 'screen_watch', jsonEncode({'want': false}), 'srv', 'vc');
      await pumpEventQueue();

      final watches = [
        for (final s in api.signals)
          if (s.type == 'screen_watch') s.payload['want'],
      ];
      expect(watches, [false, true],
          reason: 'its encryptor of its share to us is gone: a new leg');
      expect(r.fromBob.closes, 1);
      expect(r.vc.state.watchingScreenShares, {'bob'});
    });

    test('our unwatch of a 0.15.0 sharer offers its watch of ours again',
        () async {
      final r = await bothSharing();
      r.vc.debugHeardShareSdp('bob', oldSdp);
      api.signals.clear();

      await r.vc.stopWatchingScreenShare('bob');
      await pumpEventQueue();

      expect(r.toBob.closes, 1);
      expect(api.signals.where((s) => s.type == 'screen_offer'), hasLength(1));
    });

    test('ending our share watches a 0.15.0 sharer again at once', () async {
      final r = await bothSharing();
      r.vc.debugHeardShareSdp('bob', oldSdp);
      api.signals.clear();

      await r.vc.stopScreenShare();
      await pumpEventQueue();

      final watches = [
        for (final s in api.signals)
          if (s.type == 'screen_watch') s.payload['want'],
      ];
      expect(watches, [false, true],
          reason: 'it tears its leg to us down when our share ends');
    });
  });

  group('a share that fails to decrypt', () {
    test('is watched again and never runs the MLS heal ladder', () async {
      final r = await bothSharing();
      api.signals.clear();

      r.vc.debugCryptorState('bob', 'screen_video', true,
          FrameCryptorState.FrameCryptorStateDecryptionFailed);
      r.vc.debugCryptorState('bob', 'screen_video', true,
          FrameCryptorState.FrameCryptorStateMissingKey);
      await Future<void>.delayed(const Duration(milliseconds: 120));
      await pumpEventQueue();

      expect(api.heals, isEmpty, reason: 'no leaf repair brings a cryptor back');
      final watches = [
        for (final s in api.signals)
          if (s.type == 'screen_watch') s.payload['want'],
      ];
      expect(watches, [false, true]);
    });

    test('that recovers within the grace is left alone', () async {
      final r = await bothSharing();
      api.signals.clear();
      r.vc.debugCryptorState('bob', 'screen_video', true,
          FrameCryptorState.FrameCryptorStateDecryptionFailed);
      r.vc.debugCryptorState(
          'bob', 'screen_video', true, FrameCryptorState.FrameCryptorStateOk);
      await Future<void>.delayed(const Duration(milliseconds: 120));
      await pumpEventQueue();
      expect(api.signals.where((s) => s.type == 'screen_watch'), isEmpty);
    });
  });

  test('a share ending lets go of the forwarder that served it', () async {
    final r = await bothSharing(vps: true);
    await r.vc.handleSignal(
        'bob',
        'screen_assign',
        jsonEncode({
          'origin': {'peer': 'bob', 'kind': 'screen', 'stream': 's1'},
          'forwarder': 'fwd-vps',
        }),
        'srv',
        'vc');
    await pumpEventQueue();
    expect(r.vc.debugAssignedToForwarder('bob'), isTrue);
    api.fwdSignals.clear();

    await r.vc.handleSignal('bob', 'screen_state',
        jsonEncode({'enabled': false}), 'srv', 'vc');
    await pumpEventQueue();

    expect(r.vc.debugAssignedToForwarder('bob'), isFalse,
        reason: 'a restart would still count as forwarder-served');
    expect(api.fwdSignals.where((s) => s.startsWith('fwd_detach:')),
        hasLength(1));

    // Bob shares again: our watch asks him, and nothing routes it through
    // the forwarder he no longer feeds.
    await r.vc.handleSignal('bob', 'screen_state',
        jsonEncode({'enabled': true}), 'srv', 'vc');
    await r.vc.watchScreenShare('bob');
    await pumpEventQueue();
    expect(r.vc.debugAssignedToForwarder('bob'), isFalse);
    expect(api.signals.last.type, 'screen_watch');
    expect(api.signals.last.peer, 'bob');
  });

  group('#202: a watched leg that is connected, fed and black', () {
    Future<(_Rig, _Leg)> onForwarderLeg() async {
      final r = await bothSharing(vps: true);
      final egress = _Leg();
      r.vc.debugIncomingLegFactory = () => egress;
      final origin = {'peer': 'bob', 'kind': 'screen', 'stream': 's1'};
      await r.vc.handleSignal(
          'bob',
          'screen_assign',
          jsonEncode({'origin': origin, 'forwarder': 'fwd-vps'}),
          'srv',
          'vc');
      await r.vc.handleForwarderSignal('fwd-vps', 'fwd_egress_offer',
          jsonEncode({'origin': origin, 'sdp': 'v=0\r\n'}));
      await pumpEventQueue();
      expect(r.vc.getScreenShareRenderer('bob'), isNull,
          reason: 'the fake leg renders nothing');
      api.fwdSignals.clear();
      api.signals.clear();
      return (r, egress);
    }

    test('on a forwarder leg asks bob for another route, once', () async {
      final (r, egress) = await onForwarderLeg();
      expect(egress.onBlind, isNotNull);
      egress.onBlind!('400 KiB arrived in 8s, no video packet read');
      await pumpEventQueue();
      expect(api.fwdSignals.where((s) => s.startsWith('fwd_detach:')),
          hasLength(1));
      final watches = [
        for (final s in api.signals)
          if (s.type == 'screen_watch') s.payload['route'],
      ];
      expect(watches, ['direct_failed'],
          reason: 'bob skips that forwarder for us');
      expect(r.vc.debugAssignedToForwarder('bob'), isFalse);
      // The detached leg dying is not a second failure.
      egress.onDisconnected?.call();
      await pumpEventQueue();
      expect(api.signals.where((s) => s.type == 'screen_watch'), hasLength(1));
    });

    test('a blind forwarder leg whose fallback brings no offer is noticed '
        '(unwatched or watched again)', () async {
      VoiceChannelNotifier.watchNoShow = const Duration(milliseconds: 60);
      addTearDown(
          () => VoiceChannelNotifier.watchNoShow = const Duration(seconds: 20));
      final r = await bothSharing(vps: true);
      final egress = _RenderingLeg();
      r.vc.debugIncomingLegFactory = () => egress;
      final origin = {'peer': 'bob', 'kind': 'screen', 'stream': 's1'};
      await r.vc.handleSignal('bob', 'screen_assign',
          jsonEncode({'origin': origin, 'forwarder': 'fwd-vps'}), 'srv', 'vc');
      await r.vc.handleForwarderSignal('fwd-vps', 'fwd_egress_offer',
          jsonEncode({'origin': origin, 'sdp': 'v=0\r\n'}));
      await pumpEventQueue();
      expect(r.vc.getScreenShareRenderer('bob'), isNotNull,
          reason: 'onTrack made a renderer, as on the #202 leg');
      api.signals.clear();
      egress.onBlind!('400 KiB arrived in 8s, no video packet read');
      await pumpEventQueue();
      // bob never answers the direct_failed watch (signal lost, or bob at its
      // outgoing cap); the forwarder ends the detached leg.
      egress.onDisconnected?.call();
      await Future<void>.delayed(const Duration(milliseconds: 200));
      await pumpEventQueue();
      final watches =
          api.signals.where((s) => s.type == 'screen_watch').length;
      final stillWatching = r.vc.state.watchingScreenShares.contains('bob');
      expect(!stillWatching || watches > 1, isTrue,
          reason: 'after the fallback nothing ever happened: $watches '
              'screen_watch sent, still watching a dead black leg');
    });

    test('on a direct leg watches the share again from scratch', () async {
      final r = await bothSharing();
      api.signals.clear();
      r.vc.debugIncomingLegFactory = _Leg.new;
      await r.vc.handleSignal(
          'bob', 'screen_offer', jsonEncode({'sdp': 'v=0\r\n'}), 'srv', 'vc');
      await pumpEventQueue();
      final leg = r.vc.debugIncomingLeg('bob')! as _Leg;
      api.signals.clear();
      leg.onBlind!('12 frame(s) arrived in 8s, none decoded');
      await Future<void>.delayed(const Duration(milliseconds: 20));
      await pumpEventQueue();
      final watches = [
        for (final s in api.signals)
          if (s.type == 'screen_watch') s.payload['want'],
      ];
      expect(watches, [false, true]);
    });
  });

  test('a re-watch landing while the old leg closes keeps its decryptor',
      () async {
    final r = await bothSharing();
    final gate = Completer<void>();
    r.fromBob.closeGate = gate;

    final ending = r.vc.handleSignal('bob', 'screen_state',
        jsonEncode({'enabled': false}), 'srv', 'vc');
    await pumpEventQueue();
    // Bob shares again and our new leg's decryptor is made while the old
    // leg is still closing.
    final rx2 = FakeRtpReceiver('share-from-bob-2');
    await r.sframe.enableForReceiver('screen:bob', rx2, kind: 'screen_video');
    gate.complete();
    await ending;
    await pumpEventQueue();

    expect(r.factory.opens(rx2), isTrue,
        reason: "the old leg's drop must not take the new decryptor");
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

  // Windows lists a trackless sender beside the screen's on a share leg, and
  // native reads the track's kind to make a cryptor: one on it crashes the
  // app. The real app lived only because it was listed second.
  group('a share leg listing a trackless sender or receiver first', () {
    test('a direct leg seals its screen sender and nothing else', () async {
      final c = ProviderContainer(overrides: [
        voiceChannelProvider.overrideWith(_SharingToBobRoom.new),
        webRtcProvider.overrideWith(_Dc.new),
        forwarderInfoProvider.overrideWith(_NoVps.new),
      ]);
      addTearDown(c.dispose);
      final vc = c.read(voiceChannelProvider.notifier);
      addTearDown(vc.stopScreenShare);
      final factory = FakeFrameCryptorFactory();
      final sframe = FrameCryptorService(factory: factory);
      await sframe.init();
      await sframe.rotateKey(1, Uint8List(32));
      final blank = FakeRtpSender.trackless('tx-blank');
      final screen = FakeRtpSender('tx-screen');
      vc.debugDirectLegFactory = () => _PcLeg(senders: [blank, screen]);
      vc.debugAdoptCall(_Mesh()..frameCryptor = sframe,
          audioConnected: {'bob'}, captureStream: _Capture());
      vc.debugAdoptShare(originPeer: 'me-device');

      await vc.handleSignal(
          'bob', 'screen_watch', jsonEncode({'want': true}), 'srv', 'vc');
      await pumpEventQueue();

      expect(api.signals.where((s) => s.type == 'screen_offer'), hasLength(1));
      expect(factory.nativeCrashes, isEmpty,
          reason: 'native crashes on a cryptor made on a trackless sender');
      expect(factory.seals(screen), isTrue);
    });

    test('a key change seals and opens every share leg past them', () async {
      final factory = FakeFrameCryptorFactory();
      final sframe = FrameCryptorService(factory: factory);
      await sframe.init();
      await sframe.rotateKey(1, Uint8List(32));
      final c = ProviderContainer(overrides: [
        voiceChannelProvider.overrideWith(_BothSharingRoom.new),
        webRtcProvider.overrideWith(_Dc.new),
        forwarderInfoProvider.overrideWith(_Vps.new),
      ]);
      addTearDown(c.dispose);
      final vc = c.read(voiceChannelProvider.notifier);
      addTearDown(vc.stopScreenShare);
      final toBob = FakeRtpSender('tx-bob');
      final fromBob = FakeRtpReceiver('rx-bob');
      final toFwd = FakeRtpSender('tx-fwd');
      vc.debugAdoptCall(
        _Mesh()..frameCryptor = sframe,
        incomingShares: {
          'bob': _PcLeg(receivers: [FakeRtpReceiver.trackless('rx-0'), fromBob]),
        },
        forwarderIngests: {
          'fwd-vps': _PcLeg(senders: [FakeRtpSender.trackless('tx-1'), toFwd]),
        },
        audioConnected: {'bob'},
        captureStream: _Capture(),
      );
      vc.debugAdoptShare(originPeer: 'me-device', outgoingShares: {
        'bob': _PcLeg(senders: [FakeRtpSender.trackless('tx-0'), toBob]),
      });

      await vc.onEpochChanged('srv', 2, Uint8List(32));

      expect(factory.nativeCrashes, isEmpty);
      expect(factory.seals(toBob), isTrue);
      expect(factory.opens(fromBob), isTrue);
      expect(factory.seals(toFwd), isTrue);
    });
  });
}

/// A share leg on a connection that lists [senders] and [receivers].
class _PcLeg extends _Leg {
  _PcLeg({
    List<RTCRtpSender> senders = const [],
    List<RTCRtpReceiver> receivers = const [],
  }) : fakePc = _ListedPc(senders, receivers);
  final _ListedPc fakePc;

  @override
  RTCPeerConnection? get pc => fakePc;
}

class _ListedPc extends Fake implements RTCPeerConnection {
  _ListedPc(this.listedSenders, this.listedReceivers);
  final List<RTCRtpSender> listedSenders;
  final List<RTCRtpReceiver> listedReceivers;

  @override
  Future<List<RTCRtpSender>> getSenders() async => listedSenders;

  @override
  Future<List<RTCRtpReceiver>> getReceivers() async => listedReceivers;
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
  _Rig(this.vc, this.factory, this.sframe, this.toBob, this.fromBob, this.tx,
      this.rx);
  final VoiceChannelNotifier vc;
  final FakeFrameCryptorFactory factory;
  final FrameCryptorService sframe;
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

class _Signal {
  _Signal(this.peer, this.type, this.payload);
  final String peer;
  final String type;
  final Map<String, dynamic> payload;
}

class _Api implements RustLibApi {
  /// Forwarder signals we sent, as `type:payload`.
  final fwdSignals = <String>[];

  /// Voice room signals we sent, in order.
  final signals = <_Signal>[];

  /// SFrame heal pings to Rust (the MLS ladder), as `peer:escalate`.
  final heals = <String>[];

  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) async =>
      signals.add(_Signal(peerId, signalType,
          (jsonDecode(payload) as Map).cast<String, dynamic>()));

  @override
  Future<void> crateApiNetworkVoiceSframeHeal({
    required String serverId,
    required String channelId,
    required String peerId,
    required bool escalate,
  }) async =>
      heals.add('$peerId:$escalate');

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
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      null;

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
  Completer<void>? closeGate;

  @override
  Future<String> handleOffer(String sdp, {ShareSoundHearing? sound}) async =>
      'v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n';

  @override
  Future<String?> gatheredLocalSdp(
          {Duration timeout = const Duration(seconds: 10)}) async =>
      null;

  @override
  Future<bool> updateResolutionCap(int maxWidth, int maxHeight) async => true;

  @override
  Future<String> createOfferFromStream(
    MediaStream stream, {
    int maxWidth = 1920,
    int maxHeight = 1080,
    int fps = 60,
    ScreenContentProfile profile = ScreenContentProfile.motion,
    bool simulcast = false,
    MediaStreamTrack? sound,
  }) async =>
      'v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n';

  @override
  Future<void> close() async {
    closes++;
    await closeGate?.future;
  }
}

class _IngestLeg extends _Leg {
  @override
  Future<String?> gatheredLocalSdp(
          {Duration timeout = const Duration(seconds: 10)}) async =>
      'v=0';
}

class _RenderingLeg extends _Leg {
  final RTCVideoRenderer _r = RTCVideoRenderer();
  @override
  RTCVideoRenderer? get remoteRenderer => _r;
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
