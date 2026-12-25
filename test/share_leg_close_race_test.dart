/// #214: a share leg still being built when its share or call ends must not
/// keep the capture alive.
///
/// The native capture stops only when nothing holds its track any more: a
/// peer connection's sender or a renderer's sink. A leg's `close()` that ran
/// while `createOfferFromStream` waited for the native side found nothing to
/// close, and the build then finished: a peer connection nobody would ever
/// close kept capturing the shared screen or window after the person left.
library;

import 'dart:async';
import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/forwarder_info_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/share_sframe.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() {
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in ['FlutterWebRTC.Method', 'FlutterWebRTC.Event']) {
      messenger.setMockMethodCallHandler(MethodChannel(name), (_) async => null);
    }
    RustLib.initMock(api: api);
    SoundService.enabled = false;
  });
  setUp(() => FakeJsepPc.modelOfferToReceive = true);
  tearDown(() => FakeJsepPc.modelOfferToReceive = false);

  group('a leg built from a shared capture', () {
    late List<_Pc> pcs;
    late List<_Renderer> renderers;
    late List<Completer<void>> pcGates;
    late List<Completer<void>> rendererGates;

    ScreenShareService leg() {
      final s = ScreenShareService(localPeerId: 'me', iceServers: const {});
      s.debugPeerConnectionFactory = (_) async {
        final pc = _Pc('pc${pcs.length}');
        pcs.add(pc);
        if (pcGates.isNotEmpty) await pcGates.removeAt(0).future;
        return pc;
      };
      s.debugRendererFactory = () {
        final r = _Renderer(
            rendererGates.isEmpty ? null : rendererGates.removeAt(0));
        renderers.add(r);
        return r;
      };
      return s;
    }

    setUp(() {
      pcs = [];
      renderers = [];
      pcGates = [];
      rendererGates = [];
    });

    test('closed while its peer connection is made keeps nothing open',
        () async {
      final gate = Completer<void>();
      pcGates.add(gate);
      final s = leg();
      final build = s.createOfferFromStream(_capture());
      await pumpEventQueue();
      expect(pcs, hasLength(1), reason: 'the build waits for the native side');

      await s.close();
      gate.complete();
      await expectLater(build, throwsA(isA<ShareLegClosed>()));

      expect(pcs.single.closed, isTrue,
          reason: 'a connection made after the close carries the capture');
      expect(pcs.single.disposed, isTrue);
      expect(s.pc, isNull);
      expect(renderers.single.disposed, isTrue);
      expect(renderers.single.holds, isNull,
          reason: 'a preview sink holds the capture track too');
    });

    test('closed while its preview starts never shows the capture', () async {
      final gate = Completer<void>();
      rendererGates.add(gate);
      final s = leg();
      final build = s.createOfferFromStream(_capture());
      await pumpEventQueue();

      await s.close();
      gate.complete();
      await expectLater(build, throwsA(isA<ShareLegClosed>()));

      expect(pcs, isEmpty, reason: 'nothing is built after the close');
      expect(renderers.single.everHeld, isFalse);
      expect(renderers.single.disposed, isTrue,
          reason: 'the build disposes the preview it made');
    });

    test('a build that sees the close first frees its own preview', () async {
      final s = leg();
      final audioStopped = Completer<void>();
      s.debugAudioStarter = (_) async => _Audio(audioStopped);
      await s.startScreenAudioCapture('share', onPacket: (_) {});
      final gate = Completer<void>();
      rendererGates.add(gate);
      final build = s.createOfferFromStream(_capture());
      await pumpEventQueue();

      // The close waits on the share audio before it reaches the preview.
      final closing = s.close();
      gate.complete();
      await expectLater(build, throwsA(isA<ShareLegClosed>()));
      expect(renderers.single.disposed, isTrue,
          reason: 'the close finds no preview left to free');
      audioStopped.complete();
      await closing;
    });

    test('closed while its offer is made closes the connection', () async {
      final s = leg();
      final pcGate = Completer<void>();
      _Pc.offerGate = pcGate;
      addTearDown(() => _Pc.offerGate = null);
      final build = s.createOfferFromStream(_capture());
      await pumpEventQueue(times: 50);
      expect(pcs, hasLength(1));

      await s.close();
      pcGate.complete();
      await expectLater(build, throwsA(isA<ShareLegClosed>()));
      expect(pcs.single.closed, isTrue);
      expect(s.pc, isNull);
    });

    test('a build that starts over leaves the newer one standing', () async {
      final first = Completer<void>();
      pcGates.add(first);
      final s = leg();
      final older = s.createOfferFromStream(_capture());
      await pumpEventQueue();

      final newer = await s.createOfferFromStream(_capture());
      expect(newer, isNotEmpty);
      final live = s.pc;
      expect(live, same(pcs[1]));

      first.complete();
      await expectLater(older, throwsA(isA<ShareLegClosed>()));
      expect(pcs[0].closed, isTrue, reason: 'the older build closes its own');
      expect(pcs[1].closed, isFalse, reason: 'never the newer one');
      expect(s.pc, same(live));
    });

    test('offers 60 fps at the higher cap, the low layer at its own', () async {
      final s = leg();
      await s.createOfferFromStream(_capture(), fps: 60, simulcast: true);
      final sent = {
        for (final e in pcs.single.initEncodings) e.rid: e.maxBitrate,
      };
      expect(sent, {'q': 3000 * 1000, 'f': 9000 * 1000},
          reason: 'the init encodings are the only cap an offer carries');
      await s.close();
    });

    test('an undisturbed build still offers', () async {
      final s = leg();
      final sdp = await s.createOfferFromStream(_capture());
      expect(sdp, isNotEmpty);
      expect(s.pc, same(pcs.single));
      expect(pcs.single.closed, isFalse);
      expect(renderers.single.holds, isNotNull);
      await s.close();
      expect(pcs.single.closed, isTrue);
    });
  });

  group('the room', () {
    setUp(() {
      api.forwarderSignals = 0;
      api.gateForwarderSignal = null;
      api.forwarderGate = null;
      api.signals.clear();
    });

    ({ProviderContainer c, VoiceChannelNotifier vc}) room(
        {bool relayForwarder = false}) {
      final c = ProviderContainer(overrides: [
        if (relayForwarder) forwarderInfoProvider.overrideWith(_Vps.new),
        voiceChannelProvider.overrideWith(_SharingRoom.new),
        webRtcProvider.overrideWith(_Dc.new),
      ]);
      addTearDown(c.dispose);
      return (c: c, vc: c.read(voiceChannelProvider.notifier));
    }

    Future<void> relayWatch(VoiceChannelNotifier vc, String viewer) =>
        vc.handleSignal(viewer, 'screen_watch',
            jsonEncode({'want': true, 'route': 'relay'}), 'srv', 'vc');

    test('a direct leg re-offered while the room is left is never built',
        () async {
      final r = room();
      final oldClose = Completer<void>();
      final old = _Leg()..closeGate = oldClose;
      final fresh = _Leg();
      r.vc.debugDirectLegFactory = () => fresh;
      final watchClose = Completer<void>();
      final watched = _Leg()..closeGate = watchClose;
      r.vc.debugAdoptCall(_Mesh(),
          incomingShares: {'sharer': watched},
          audioConnected: {'v1'},
          captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me', outgoingShares: {'v1': old});

      // A re-offer to v1 waits for its old leg to close...
      final rebuild = r.vc.debugSendScreenShareTo('v1');
      await pumpEventQueue();
      // ...while the leave empties the share maps and waits on the watch.
      final leave = r.vc.leaveChannel();
      await pumpEventQueue();
      oldClose.complete();
      await pumpEventQueue();
      watchClose.complete();
      await leave;
      await rebuild;
      await pumpEventQueue();

      expect(r.vc.debugDirectLeg('v1'), isNull);
      expect(fresh.offeredFrom, isNull,
          reason: 'a leg built from the capture after its teardown emptied '
              'the maps is never closed and keeps it capturing');
    });

    test('a re-offer asked while the room is left builds nothing', () async {
      final r = room();
      var built = 0;
      r.vc.debugDirectLegFactory = () {
        built++;
        return _Leg();
      };
      final watchClose = Completer<void>();
      r.vc.debugAdoptCall(_Mesh(),
          incomingShares: {'sharer': _Leg()..closeGate = watchClose},
          audioConnected: {'v1'},
          captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      final leave = r.vc.leaveChannel();
      await pumpEventQueue();
      await r.vc.debugSendScreenShareTo('v1');
      watchClose.complete();
      await leave;

      expect(built, 0, reason: 'the share is ending: no leg is made');
      expect(r.vc.debugDirectLeg('v1'), isNull);
    });

    test('a re-offer that loses to a newer one leaves the newer leg',
        () async {
      final r = room();
      final first = _Leg()..offerGate = Completer<void>();
      final second = _Leg();
      final legs = [first, second];
      r.vc.debugDirectLegFactory = () => legs.removeAt(0);
      r.vc.debugAdoptCall(_Mesh(),
          audioConnected: {'v1'}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      final older = r.vc.debugSendScreenShareTo('v1');
      await pumpEventQueue();
      await r.vc.debugSendScreenShareTo('v1');
      first.offerGate!.complete();
      await older;

      expect(first.closes, greaterThan(0));
      expect(r.vc.debugDirectLeg('v1'), same(second),
          reason: 'the older build failing must not take the newer slot');
      await r.vc.stopScreenShare();
    });

    test('a re-offer finding a newer leg in the slot keeps that leg',
        () async {
      final r = room();
      final oldClose = Completer<void>();
      final old = _Leg()..closeGate = oldClose;
      final late = _Leg();
      final newer = _Leg();
      final legs = [late, newer];
      r.vc.debugDirectLegFactory = () => legs.removeAt(0);
      r.vc.debugAdoptCall(_Mesh(),
          audioConnected: {'v1'}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me', outgoingShares: {'v1': old});

      // The first re-offer waits for the old leg to close; a second one
      // finds the slot empty meanwhile and takes it.
      final first = r.vc.debugSendScreenShareTo('v1');
      await pumpEventQueue();
      await r.vc.debugSendScreenShareTo('v1');
      expect(r.vc.debugDirectLeg('v1'), same(newer));
      oldClose.complete();
      await first;

      expect(r.vc.debugDirectLeg('v1'), same(newer),
          reason: 'overwriting the slot strands the newer leg unclosed');
      expect(late.offeredFrom, isNull);
      await r.vc.stopScreenShare();
    });

    test('a forwarder ingest re-offered while the room is left is never built',
        () async {
      final r = room();
      final oldClose = Completer<void>();
      final old = _Leg()..closeGate = oldClose;
      final fresh = _Leg();
      r.vc.debugIngestLegFactory = () => fresh;
      final watchClose = Completer<void>();
      r.vc.debugAdoptCall(await _keyedMesh(),
          incomingShares: {'sharer': _Leg()..closeGate = watchClose},
          forwarderIngests: {'fwd-vps': old},
          captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      // The ingest is offered again once its old leg closes...
      final reoffer = r.vc.debugReofferIngest('fwd-vps');
      await pumpEventQueue();
      // ...while the leave tears the branch down and waits on the watch.
      final leave = r.vc.leaveChannel();
      await pumpEventQueue();
      final signalsAtLeave = api.forwarderSignals;
      oldClose.complete();
      await pumpEventQueue();
      watchClose.complete();
      await leave;
      await reoffer;
      await pumpEventQueue();

      expect(fresh.offeredFrom, isNull,
          reason: 'an ingest built from the capture after the leave keeps it');
      expect(api.forwarderSignals, signalsAtLeave,
          reason: 'nothing registers a stream that is gone at the forwarder');
    });

    test('an ingest whose branch is torn down while it registers is never '
        'built', () async {
      final r = room();
      final old = _Leg();
      final fresh = _Leg();
      r.vc.debugIngestLegFactory = () => fresh;
      final watchClose = Completer<void>();
      r.vc.debugAdoptCall(await _keyedMesh(),
          incomingShares: {'sharer': _Leg()..closeGate = watchClose},
          forwarderIngests: {'fwd-vps': old},
          captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      // The second registration is the new ingest's own; hold it there.
      final registered = Completer<void>();
      api.gateForwarderSignal = 2;
      api.forwarderGate = registered;
      final reoffer = r.vc.debugReofferIngest('fwd-vps');
      await pumpEventQueue();
      expect(api.forwarderSignals, 2, reason: 'held in the second register');
      final leave = r.vc.leaveChannel();
      await pumpEventQueue();
      registered.complete();
      await pumpEventQueue();
      watchClose.complete();
      await leave;
      await reoffer;
      await pumpEventQueue();

      expect(fresh.offeredFrom, isNull,
          reason: 'a branch torn down meanwhile never closes this ingest');
    });
    test('R1: Stop sharing while a viewer leg is still being built stops the '
        'share', () async {
      final r = room();
      final building = _Leg()
        ..offerGate = Completer<void>()
        ..closeGate = Completer<void>();
      r.vc.debugDirectLegFactory = () => building;
      final capture = _TrackedCapture();
      r.vc.debugAdoptCall(_Mesh(),
          audioConnected: {'v1', 'v2'}, captureStream: capture);
      r.vc.debugAdoptShare(originPeer: 'me', outgoingShares: {'v2': _Leg()});

      // v1 pressed Watch: its leg is in the map and waits on the native offer.
      final build = r.vc.debugSendScreenShareTo('v1');
      await pumpEventQueue();
      expect(r.vc.debugDirectLeg('v1'), same(building));

      Object? stopError;
      final stop = r.vc.stopScreenShare().catchError((Object e) {
        stopError = e;
      });
      await pumpEventQueue();
      // The native offer returns while the stop closes the legs.
      building.offerGate!.complete();
      await pumpEventQueue();
      building.closeGate!.complete();
      await stop;
      await build;
      await pumpEventQueue();

      expect(stopError, isNull, reason: 'stop threw: $stopError');
      expect(capture.disposed, isTrue,
          reason: 'the capture must stop when Stop sharing is pressed');
      expect(r.c.read(voiceChannelProvider).isScreenSharing, isFalse);
    });

    test('a direct leg built just before a stop sends no offer', () async {
      final r = room();
      final mesh = await _keyedMesh();
      final sendersGate = Completer<void>();
      final leg = _SealLeg(FakeRtpSender('screen-1'), sendersGate);
      r.vc.debugDirectLegFactory = () => leg;
      r.vc.debugAdoptCall(mesh, audioConnected: {'v1'}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      // The offer is made; the build now seals the leg's senders.
      final build = r.vc.debugSendScreenShareTo('v1');
      await pumpEventQueue();
      await r.vc.stopScreenShare();
      sendersGate.complete();
      await build;

      expect(api.signals, isNot(contains('screen_offer')),
          reason: 'an offer for a closed leg builds a leg on the viewer that '
              'never connects');
    });

    test('an ingest built just before a stop sends no offer', () async {
      final r = room();
      final sdpGate = Completer<void>();
      final fresh = _Leg()..sdpGate = sdpGate;
      r.vc.debugIngestLegFactory = () => fresh;
      r.vc.debugAdoptCall(await _keyedMesh(),
          forwarderIngests: {'fwd-vps': _Leg()}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      // The ingest is made and waits on its gathered SDP when the stop lands.
      final reoffer = r.vc.debugReofferIngest('fwd-vps');
      await pumpEventQueue();
      expect(fresh.offeredFrom, isNotNull);
      await r.vc.stopScreenShare();
      sdpGate.complete();
      await reoffer;

      expect(api.signals, isNot(contains('fwd_ingest_offer')),
          reason: 'the forwarder was told the stream is gone');
    });

    test('an epoch change seals the forwarder ingest even when a leg comes '
        'and goes meanwhile', () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final sendersGate = Completer<void>();
      final toFwd = FakeRtpSender('screen-fwd');
      r.vc.debugDirectLegFactory = () => _Leg();
      r.vc.debugAdoptCall(mesh,
          audioConnected: {'v1', 'v3'},
          forwarderIngests: {'fwd-vps': _SealLeg(toFwd)},
          captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me', outgoingShares: {
        'v1': _SealLeg(FakeRtpSender('screen-v1'), sendersGate),
      });

      Object? error;
      final rotate = r.vc
          .onEpochChanged('srv', 2, Uint8List(32))
          .catchError((Object e) => error = e);
      await pumpEventQueue();
      // A viewer presses Watch while v1's senders are listed.
      final watch = r.vc.debugSendScreenShareTo('v3');
      sendersGate.complete();
      await rotate;
      await watch;

      expect(error, isNull, reason: 'the rotation threw: $error');
      expect(factory.seals(toFwd), isTrue,
          reason: 'an ingest missing the rotation keeps the old key index');
    });

    test('a viewer leg after a stale share cryptor still goes out sealed',
        () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final sendersGate = Completer<void>();
      // libwebrtc names a sender after its track: both legs carry the same id.
      final dead = FakeRtpSender('screen-1');
      final next = FakeRtpSender('screen-1');
      final legs = [_SealLeg(dead, sendersGate), _SealLeg(next)];
      r.vc.debugDirectLegFactory = () => legs.removeAt(0);
      r.vc.debugAdoptCall(mesh, audioConnected: {'v1'}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      // A build lists its senders while Stop sharing drops `screen:v1`; its
      // cryptor lands after the drop, on a sender that is going away.
      final build = r.vc.debugSendScreenShareTo('v1');
      await pumpEventQueue();
      await r.vc.stopScreenShare();
      sendersGate.complete();
      await build;
      expect(factory.seals(dead), isTrue,
          reason: 'precondition: the late cryptor sits under screen:v1');

      // The next share to the same viewer.
      r.vc.debugAdoptCall(mesh, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');
      api.signals.clear();
      await r.vc.debugSendScreenShareTo('v1');

      expect(api.signals, contains('screen_offer'));
      expect(factory.seals(next), isTrue,
          reason: 'a share sender must never leave unsealed');
      await r.vc.stopScreenShare();
    });

    test('an ingest a key change listed first is sealed or never offered',
        () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final toFwd = FakeRtpSender('screen-1');
      r.vc.debugIngestLegFactory = () => _SealLeg(toFwd);
      r.vc.debugAdoptCall(mesh,
          forwarderIngests: {'fwd-vps': _Leg()}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      // The new ingest registers. A key change seals it through its own listing
      // of the leg's senders, whose wrapper is another object than ours.
      final registered = Completer<void>();
      api.gateForwarderSignal = 2;
      api.forwarderGate = registered;
      final reoffer = r.vc.debugReofferIngest('fwd-vps');
      await pumpEventQueue();
      expect(api.forwarderSignals, 2, reason: 'held in the second register');
      await mesh.frameCryptor!.enableForSender(
          ingestCryptorName('fwd-vps', 2), FakeRtpSender('screen-1'),
          kind: 'screen_video');
      registered.complete();
      await reoffer;

      expect(
          !api.signals.contains('fwd_ingest_offer') || factory.seals(toFwd),
          isTrue,
          reason: 'an unsealed ingest hands the share to the forwarder in clear');
      expect(factory.seals(toFwd), isTrue,
          reason: 'the ingest takes that cryptor over');
      await r.vc.stopScreenShare();
    });

    test('an older build that lost its slot leaves the newer leg sealed',
        () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final sendersGate = Completer<void>();
      final older = FakeRtpSender('screen-1');
      final newer = FakeRtpSender('screen-1');
      final legs = [_SealLeg(older, sendersGate), _SealLeg(newer)];
      r.vc.debugDirectLegFactory = () => legs.removeAt(0);
      r.vc.debugAdoptCall(mesh, audioConnected: {'v1'}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      // The older build lists its senders while a re-offer replaces it.
      final first = r.vc.debugSendScreenShareTo('v1');
      await pumpEventQueue();
      await r.vc.debugSendScreenShareTo('v1');
      expect(factory.seals(newer), isTrue);
      sendersGate.complete();
      await first;

      expect(factory.seals(newer), isTrue,
          reason: 'a closed leg taking the cryptor over unseals the live one');
      expect(factory.seals(older), isFalse);
      await r.vc.stopScreenShare();
    });

    test('an epoch change puts no cryptor on a leg closed meanwhile',
        () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final sendersGate = Completer<void>();
      final toV2 = FakeRtpSender('screen-v2');
      r.vc.debugAdoptCall(mesh,
          audioConnected: {'v1', 'v2'}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me', outgoingShares: {
        'v1': _SealLeg(FakeRtpSender('screen-v1'), sendersGate),
        'v2': _SealLeg(toV2),
      });

      final rotate = r.vc.onEpochChanged('srv', 2, Uint8List(32));
      await pumpEventQueue();
      // Stop sharing closes both legs and drops their cryptors meanwhile.
      await r.vc.stopScreenShare();
      sendersGate.complete();
      await rotate;

      expect(factory.seals(toV2), isFalse,
          reason: 'a cryptor made after the drop blocks the next leg to v2');
    });

    test('a viewer leg whose sender cannot be sealed is never offered',
        () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final toV1 = FakeRtpSender('screen-1');
      factory.failSender = (s) => identical(s, toV1);
      r.vc.debugDirectLegFactory = () => _SealLeg(toV1);
      r.vc.debugAdoptCall(mesh, audioConnected: {'v1'}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      await r.vc.debugSendScreenShareTo('v1').catchError((Object _) {});

      expect(api.signals, isNot(contains('screen_offer')));
      expect(r.vc.debugDirectLeg('v1'), isNull);
      await r.vc.stopScreenShare();
    });

    test('an ingest whose sender cannot be sealed is never offered', () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final toFwd = FakeRtpSender('screen-1');
      factory.failSender = (s) => identical(s, toFwd);
      r.vc.debugIngestLegFactory = () => _SealLeg(toFwd);
      r.vc.debugAdoptCall(mesh,
          forwarderIngests: {'fwd-vps': _Leg()}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      await r.vc.debugReofferIngest('fwd-vps');

      expect(api.signals, isNot(contains('fwd_ingest_offer')),
          reason: 'the forwarder ends DTLS: it would read the share in clear');
      await r.vc.stopScreenShare();
    });

    test('a viewer leg whose senders cannot be listed is never offered',
        () async {
      final r = room();
      final mesh = await _keyedMesh();
      r.vc.debugDirectLegFactory =
          () => _SealLeg(FakeRtpSender('screen-1'), null, true);
      r.vc.debugAdoptCall(mesh, audioConnected: {'v1'}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      await r.vc.debugSendScreenShareTo('v1').catchError((Object _) {});

      expect(api.signals, isNot(contains('screen_offer')),
          reason: 'a leg we could not seal must not be offered as sealed');
      await r.vc.stopScreenShare();
    });

    Future<void> watch(VoiceChannelNotifier vc, String viewer) =>
        vc.handleSignal(
            viewer,
            'screen_watch',
            jsonEncode({
              'want': true,
              'route': 'direct',
              'fwd_capable': true,
            }),
            'srv',
            'vc');

    test('promoting a viewer that holds a direct leg keeps that live leg '
        'sealed until it closes', () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final toF1 = FakeRtpSender('screen-1');
      final ingestToF1 = FakeRtpSender('screen-1');
      final direct = _SealLeg(toF1);
      final ingest = _SealLeg(ingestToF1)..sdpGate = Completer<void>();
      r.vc.debugDirectLegFactory = () => direct;
      r.vc.debugIngestLegFactory = () => ingest;
      r.vc.debugAdoptCall(mesh,
          audioConnected: {'f1', 'f2'}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      // f1 watches first: one direct copy, sealed.
      await watch(r.vc, 'f1');
      expect(api.signals, contains('screen_offer'));
      expect(factory.seals(toF1), isTrue);

      // f2 watches: past the direct-copy budget f1 is promoted to carry it.
      // Hold the new ingest after it is sealed, before its offer.
      final w2 = watch(r.vc, 'f2');
      await pumpEventQueue();
      expect(r.vc.debugDirectLeg('f1'), same(direct),
          reason: 'precondition: the direct leg to f1 is still live');
      expect(factory.seals(toF1), isTrue,
          reason: 'the ingest build took the cryptor off the LIVE direct leg');
      ingest.sdpGate!.complete();
      await w2;
      expect(factory.seals(ingestToF1), isTrue);
      await r.vc.stopScreenShare();
    });

    test('a direct leg to a branch head leaves its live ingest sealed',
        () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final toIngest = FakeRtpSender('screen-1');
      final toDirect = FakeRtpSender('screen-1');
      r.vc.debugDirectLegFactory = () => _SealLeg(toDirect);
      r.vc.debugAdoptCall(mesh,
          forwarderIngests: {'f1': _SealLeg(toIngest)},
          peerForwarders: {'f1'},
          audioConnected: {'f1'},
          captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');
      await r.vc.onEpochChanged('srv', 2, Uint8List(32));
      expect(factory.seals(toIngest), isTrue,
          reason: 'precondition: the live ingest is sealed');

      await r.vc.debugSendScreenShareTo('f1');

      expect(factory.seals(toDirect), isTrue);
      expect(factory.seals(toIngest), isTrue,
          reason: 'the direct build took the cryptor off the LIVE ingest');
      await r.vc.stopScreenShare();
      expect(factory.seals(toIngest), isFalse,
          reason: 'the branch teardown must drop the ingest cryptor');
      expect(factory.seals(toDirect), isFalse);
    });

    test('an ingest build that fails drops only its own cryptor', () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final toDirect = FakeRtpSender('screen-1');
      final toIngest = FakeRtpSender('screen-1');
      r.vc.debugDirectLegFactory = () => _SealLeg(toDirect);
      r.vc.debugIngestLegFactory = () => _SealLeg(toIngest)..sdp = null;
      r.vc.debugAdoptCall(mesh,
          forwarderIngests: {'f1': _Leg()},
          peerForwarders: {'f1'},
          audioConnected: {'f1'},
          captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');
      await r.vc.debugSendScreenShareTo('f1');
      expect(factory.seals(toDirect), isTrue);
      api.signals.clear();

      await r.vc.debugReofferIngest('f1');

      expect(api.signals, isNot(contains('fwd_ingest_offer')));
      expect(factory.seals(toIngest), isFalse,
          reason: 'a failed ingest keeps no cryptor');
      expect(factory.seals(toDirect), isTrue,
          reason: 'the failed ingest took the direct leg\'s cryptor with it');
      await r.vc.stopScreenShare();
    });

    test('healing a branch head seals its ingest under one cryptor', () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final toIngest = FakeRtpSender('screen-1');
      r.vc.debugAdoptCall(mesh,
          forwarderIngests: {'f1': _SealLeg(toIngest)},
          peerForwarders: {'f1'},
          audioConnected: {'f1'},
          captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');
      await r.vc.onEpochChanged('srv', 2, Uint8List(32));
      expect(factory.seals(toIngest), isTrue);

      await r.vc.debugSframeHealReapply('f1');

      expect(
          factory.made
              .where((c) => identical(c.sender, toIngest) && !c.disposed)
              .length,
          1,
          reason: 'a second cryptor on one sender encrypts every frame twice');
      await r.vc.stopScreenShare();
    });

    test('re-offering an ingest leaves a direct leg to its head sealed',
        () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final toDirect = FakeRtpSender('screen-1');
      final toIngest = FakeRtpSender('screen-1');
      r.vc.debugDirectLegFactory = () => _SealLeg(toDirect);
      r.vc.debugIngestLegFactory = () => _SealLeg(toIngest);
      r.vc.debugAdoptCall(mesh,
          forwarderIngests: {'f1': _Leg()},
          peerForwarders: {'f1'},
          audioConnected: {'f1'},
          captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');
      await r.vc.debugSendScreenShareTo('f1');
      expect(factory.seals(toDirect), isTrue);

      await r.vc.debugReofferIngest('f1');

      expect(factory.seals(toIngest), isTrue);
      expect(factory.seals(toDirect), isTrue,
          reason: 'the ingest drop took the direct leg\'s cryptor with it');
      await r.vc.stopScreenShare();
    });

    /// A room whose ingest to the relay's forwarder is up and sealed; every
    /// further ingest is a sealable leg in `legs`.
    Future<
        ({
          VoiceChannelNotifier vc,
          FakeFrameCryptorFactory factory,
          _SealLeg old,
          List<_SealLeg> legs,
        })> ingesting() async {
      final r = room(relayForwarder: true);
      final mesh = await _keyedMesh();
      final legs = <_SealLeg>[];
      r.vc.debugIngestLegFactory = () {
        // libwebrtc names a sender after its track: every leg has the same id.
        legs.add(_SealLeg(FakeRtpSender('screen-1')));
        return legs.last;
      };
      r.vc.debugAdoptCall(mesh, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');
      await relayWatch(r.vc, 'y');
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final old = legs.removeLast();
      expect(factory.seals(old.sender), isTrue);
      expect(api.signals, contains('fwd_ingest_offer'));
      api.signals.clear();
      return (vc: r.vc, factory: factory, old: old, legs: legs);
    }

    for (final (how, end) in <(
      String,
      Future<void> Function(VoiceChannelNotifier vc, _SealLeg old)
    )>[
      ('its branch ended', (vc, _) => vc.handleForwarderSignal(
          'fwd-vps',
          'fwd_error',
          jsonEncode({
            'origin': {'peer': 'me'},
            'code': 'shutting_down',
          }))),
      ('its size changed', (vc, _) => vc.debugReofferIngest('fwd-vps')),
      ('its leg died', (_, old) async => old.onDisconnected!()),
    ]) {
      test('a new ingest stays sealed when the old one closes late, $how',
          () async {
        final r = await ingesting();
        r.old.closeGate = Completer<void>();
        final ending = end(r.vc, r.old);
        await pumpEventQueue();
        expect(r.old.closes, 1);
        expect(r.factory.seals(r.old.sender), isTrue,
            reason: 'a leg still closing still sends');

        // Another viewer lands on the same forwarder meanwhile.
        await relayWatch(r.vc, 'z');
        expect(api.signals, contains('fwd_ingest_offer'));
        final fresh = r.legs.single;
        expect(r.factory.seals(fresh.sender), isTrue);

        // The room's key changes with both legs there.
        await r.vc.onEpochChanged('srv', 2, Uint8List(32));
        r.old.closeGate!.complete();
        await ending;
        await pumpEventQueue();

        expect(fresh.closes, 0);
        expect(r.factory.seals(fresh.sender), isTrue,
            reason: 'the forwarder ends DTLS: it now reads the share in clear');
        expect(r.factory.seals(r.old.sender), isFalse,
            reason: 'a closed ingest keeps no cryptor');
        await r.vc.stopScreenShare();
        expect(r.factory.seals(fresh.sender), isFalse);
      });
    }

    test('an ingest build that fails late leaves the next one sealed',
        () async {
      final r = await ingesting();
      final failing = _SealLeg(FakeRtpSender('screen-1'))
        ..sdp = null
        ..closeGate = Completer<void>();
      final fresh = _SealLeg(FakeRtpSender('screen-1'));
      final next = [failing, fresh];
      r.vc.debugIngestLegFactory = () => next.removeAt(0);
      final reoffer = r.vc.debugReofferIngest('fwd-vps');
      await pumpEventQueue();
      expect(failing.closes, 1);
      await relayWatch(r.vc, 'z');
      expect(r.factory.seals(fresh.sender), isTrue);
      failing.closeGate!.complete();
      await reoffer;

      expect(fresh.closes, 0);
      expect(r.factory.seals(fresh.sender), isTrue);
      await r.vc.stopScreenShare();
    });

    test('an ingest that fails to close keeps its seal', () async {
      final r = await ingesting();
      r.old.closeFails = true;
      await r.vc.stopScreenShare();

      expect(r.old.closes, 1);
      expect(r.factory.seals(r.old.sender), isTrue,
          reason: 'it may still be sending');
      expect(api.signals, contains('fwd_stream_unregister'));
    });

    test('a leave waits for an ingest still closing before the seals go',
        () async {
      final r = await ingesting();
      r.old.closeGate = Completer<void>();
      final reoffer = r.vc.debugReofferIngest('fwd-vps');
      await pumpEventQueue();
      var left = false;
      final leave = r.vc.leaveChannel().then((_) => left = true);
      await pumpEventQueue();
      expect(left, isFalse, reason: 'the leave drops every cryptor of the room');
      r.old.closeGate!.complete();
      await reoffer;
      await leave;
      expect(left, isTrue);
    });

    test('an answer that arrives before our offer left is ignored', () async {
      final r = await ingesting();
      final fresh = _SealLeg(FakeRtpSender('screen-1'), Completer<void>());
      r.vc.debugIngestLegFactory = () => fresh;
      final reoffer = r.vc.debugReofferIngest('fwd-vps');
      await pumpEventQueue();
      expect(fresh.offeredFrom, isNotNull);
      expect(r.factory.seals(fresh.sender), isFalse,
          reason: 'precondition: made, not sealed yet');
      Future<void> answer() => r.vc.handleForwarderSignal(
          'fwd-vps',
          'fwd_ingest_answer',
          jsonEncode({
            'origin': {'peer': 'me'},
            'sdp': 'v=0',
          }));

      await answer();
      expect(fresh.answers, isEmpty,
          reason: 'an answer connects the leg, and it would send in clear');
      fresh.fakePc.gate!.complete();
      await reoffer;
      expect(r.factory.seals(fresh.sender), isTrue);
      await answer();
      expect(fresh.answers, hasLength(1));
      await r.vc.stopScreenShare();
    });

    for (final (what, sframe) in [
      ('is gone', null),
      ('holds no key', FrameCryptorService(factory: FakeFrameCryptorFactory())),
    ]) {
      test('an ingest is not offered once the room key service $what',
          () async {
        final r = await ingesting();
        final leg = _SealLeg(FakeRtpSender('screen-1'))
          ..offerGate = Completer<void>();
        r.vc.debugIngestLegFactory = () => leg;
        final reoffer = r.vc.debugReofferIngest('fwd-vps');
        await pumpEventQueue();
        r.vc.service!.frameCryptor = sframe;
        leg.offerGate!.complete();
        await reoffer;

        expect(api.signals, isNot(contains('fwd_ingest_offer')),
            reason: 'the forwarder would read the share in clear');
        await r.vc.stopScreenShare();
      });
    }

    test('an ingest build that fails after its branch ended leaves the next '
        'branch there alone', () async {
      final r = await ingesting();
      final failing = _SealLeg(FakeRtpSender('screen-1'))
        ..sdp = null
        ..sdpGate = Completer<void>();
      final fresh = _SealLeg(FakeRtpSender('screen-1'));
      final next = [failing, fresh];
      r.vc.debugIngestLegFactory = () => next.removeAt(0);
      final reoffer = r.vc.debugReofferIngest('fwd-vps');
      await pumpEventQueue();
      await r.vc.handleForwarderSignal(
          'fwd-vps',
          'fwd_error',
          jsonEncode({
            'origin': {'peer': 'me'},
            'code': 'shutting_down',
          }));
      await relayWatch(r.vc, 'z');
      expect(fresh.offeredFrom, isNotNull);
      failing.sdpGate!.complete();
      await reoffer;
      expect(fresh.closes, 0);
      await r.vc.stopScreenShare();
      expect(fresh.closes, 1, reason: 'its branch was dropped, not closed');
    });

    test('an ingest build that fails as the share stops still ends the stream',
        () async {
      final r = await ingesting();
      final failing = _SealLeg(FakeRtpSender('screen-1'))
        ..sdp = null
        ..sdpGate = Completer<void>();
      r.vc.debugIngestLegFactory = () => failing;
      final audioStopped = Completer<void>();
      r.vc.debugShareAudioStarter = (_) async => _Audio(audioStopped);
      r.vc.debugAdoptShare(originPeer: 'me', shareAudio: true);
      await r.vc.debugStartShareAudio();
      final reoffer = r.vc.debugReofferIngest('fwd-vps');
      await pumpEventQueue();
      final stop = r.vc.stopScreenShare();
      await pumpEventQueue();
      failing.sdpGate!.complete();
      await reoffer;
      audioStopped.complete();
      await stop;
      expect(api.signals, contains('fwd_stream_unregister'),
          reason: 'the forwarder keeps a stream nobody shares');
    });

    test('two size changes at once leave no ingest behind', () async {
      final r = room(relayForwarder: true);
      final legs = <_CapLeg>[];
      r.vc.debugIngestLegFactory = () {
        legs.add(_CapLeg());
        return legs.last;
      };
      r.vc.debugAdoptCall(await _keyedMesh(), captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');
      await relayWatch(r.vc, 'y');
      final first = r.vc.debugReofferIngest('fwd-vps');
      final second = r.vc.debugReofferIngest('fwd-vps');
      await pumpEventQueue();
      expect(legs.single.caps, hasLength(2));
      legs.first.caps[0].complete(false);
      await first;
      expect(legs, hasLength(2));
      legs.first.caps[1].complete(false);
      await second;
      expect(legs, hasLength(2), reason: 'the size is right by now');
      expect(legs.last.closes, 0);
      await r.vc.stopScreenShare();
      expect([for (final l in legs) l.closes], [1, 1],
          reason: 'a leg never closed keeps the capture running');
    });

    test('a size change under way as the branch ends keeps the seal until the '
        'connection closed', () async {
      final r = room(relayForwarder: true);
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final sender = FakeRtpSender('screen-1');
      final pc = _GatePc(sender);
      // The real service: its second close returns while the first still runs.
      final leg = ScreenShareService(localPeerId: 'me', iceServers: const {})
        ..debugAdoptOutgoingPc(pc,
            maxWidth: 1280,
            maxHeight: 720,
            fps: 30,
            connected: true,
            simulcast: true,
            answered: true);
      r.vc.debugAdoptCall(mesh,
          forwarderIngests: {'fwd-vps': leg}, captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');
      await r.vc.onEpochChanged('srv', 2, Uint8List(32));
      expect(factory.seals(sender), isTrue);
      pc.statsGate = Completer<void>();
      pc.closeGate = Completer<void>();

      final reoffer = r.vc.debugReofferIngest('fwd-vps');
      await pumpEventQueue();
      final ending = r.vc.handleForwarderSignal(
          'fwd-vps',
          'fwd_error',
          jsonEncode({
            'origin': {'peer': 'me'},
            'code': 'shutting_down',
          }));
      await pumpEventQueue();
      expect(pc.closing, 1);
      pc.statsGate!.complete();
      await pumpEventQueue();
      expect(factory.seals(sender), isTrue,
          reason: 'the connection still closes and may still send');
      pc.closeGate!.complete();
      await ending;
      await reoffer;
      expect(factory.seals(sender), isFalse);
      await r.vc.stopScreenShare();
    });

    test('an epoch change survives a forwarder branch torn down meanwhile',
        () async {
      final r = room();
      final mesh = await _keyedMesh();
      final factory = mesh.frameCryptor!.factory as FakeFrameCryptorFactory;
      final sendersGate = Completer<void>();
      final toB = FakeRtpSender('screen-b');
      r.vc.debugAdoptCall(mesh,
          forwarderIngests: {
            'fwd-a': _SealLeg(FakeRtpSender('screen-a'), sendersGate),
            'fwd-b': _SealLeg(toB),
          },
          captureStream: _capture());
      r.vc.debugAdoptShare(originPeer: 'me');

      Object? error;
      final rotate = r.vc
          .onEpochChanged('srv', 2, Uint8List(32))
          .catchError((Object e) => error = e);
      await pumpEventQueue();
      // Stop sharing tears both branches down while fwd-a's senders list.
      await r.vc.stopScreenShare();
      sendersGate.complete();
      await rotate;

      expect(error, isNull, reason: 'the rotation threw: $error');
      expect(factory.seals(toB), isFalse,
          reason: 'a cryptor made after the drop blocks the next ingest there');
    });
  });
}

Future<VoiceChannelService> _keyedMesh() async {
  final mesh = _Mesh();
  final sframe = FrameCryptorService(factory: FakeFrameCryptorFactory());
  await sframe.init();
  await sframe.rotateKey(1, Uint8List(32));
  mesh.frameCryptor = sframe;
  return mesh;
}

MediaStream _capture() => _Capture();

class _TrackedCapture extends _Capture {
  bool disposed = false;
  @override
  Future<void> dispose() async => disposed = true;
}

/// A leg whose connection lists [sender], optionally held on [sendersGate].
class _SealLeg extends _Leg {
  _SealLeg(this.sender, [Completer<void>? sendersGate, bool listFails = false])
      : fakePc = _SenderPc([sender], sendersGate, listFails);
  final RTCRtpSender sender;
  final _SenderPc fakePc;

  @override
  RTCPeerConnection? get pc => fakePc;
}

class _SenderPc extends Fake implements RTCPeerConnection {
  _SenderPc(this.listed, this.gate, this.listFails);
  final List<RTCRtpSender> listed;
  final Completer<void>? gate;
  final bool listFails;

  @override
  Future<List<RTCRtpSender>> getSenders() async {
    await gate?.future;
    if (listFails) throw StateError('native: no such peer connection');
    return listed;
  }
}

class _Capture implements MediaStream {
  final _track = FakeJsepTrack('screen-1', kind: 'video');

  @override
  String get id => 'capture';

  @override
  String get ownerTag => 'local';

  @override
  List<MediaStreamTrack> getTracks() => [_track];

  @override
  List<MediaStreamTrack> getVideoTracks() => [_track];

  @override
  List<MediaStreamTrack> getAudioTracks() => const [];

  @override
  Future<void> dispose() async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class _Pc extends FakeJsepPc {
  _Pc(super.name);
  static Completer<void>? offerGate;
  bool disposed = false;
  List<RTCRtpEncoding> initEncodings = const [];

  @override
  Future<RTCSessionDescription> createOffer(
      [Map<String, dynamic>? constraints]) async {
    final gate = offerGate;
    if (gate != null) await gate.future;
    return super.createOffer(constraints);
  }

  @override
  Future<RTCRtpTransceiver> addTransceiver(
      {MediaStreamTrack? track,
      RTCRtpMediaType? kind,
      RTCRtpTransceiverInit? init}) async {
    initEncodings = init?.sendEncodings ?? const [];
    await addTrack(track!);
    return all.last;
  }

  // No sender parameters to cap: the cap math is not under test here.
  @override
  Future<List<RTCRtpSender>> getSenders() async => const [];

  @override
  Future<void> dispose() async => disposed = true;
}

class _Renderer extends RTCVideoRenderer {
  _Renderer(this.gate);
  final Completer<void>? gate;
  MediaStream? holds;
  bool everHeld = false;
  bool initialized = false;
  bool disposed = false;

  @override
  Future<void> initialize() async {
    await gate?.future;
    initialized = true;
  }

  @override
  MediaStream? get srcObject => holds;

  @override
  set srcObject(MediaStream? stream) {
    if (disposed) throw 'Can\'t set srcObject: The RTCVideoRenderer is disposed';
    if (!initialized) throw 'Call initialize before setting the stream';
    holds = stream;
    if (stream != null) everHeld = true;
  }

  @override
  Future<void> dispose() async {
    if (disposed) return;
    holds = null;
    disposed = true;
    await super.dispose();
  }
}

class _Audio implements ShareAudioCapture {
  _Audio(this.stopped);
  final Completer<void> stopped;

  @override
  bool get isActive => !stopped.isCompleted;

  @override
  Future<void> stop() => stopped.future;
}

/// A leg that, like the real one, loses a build to a close made meanwhile.
class _Leg extends ScreenShareService {
  _Leg() : super(localPeerId: 'me', iceServers: const {});
  Completer<void>? closeGate;
  Completer<void>? offerGate;
  Completer<void>? sdpGate;
  MediaStream? offeredFrom;
  int closes = 0;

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
    final before = closes;
    await offerGate?.future;
    if (closes != before) throw const ShareLegClosed();
    return 'v=0';
  }

  /// What gathering yields; null fails the build after it is sealed.
  String? sdp = 'v=0';

  @override
  Future<String?> gatheredLocalSdp(
      {Duration timeout = const Duration(seconds: 10)}) async {
    await sdpGate?.future;
    return sdp;
  }

  @override
  Future<void> stopScreenAudioCapture() async {}

  bool closeFails = false;

  @override
  Future<void> close() async {
    closes++;
    await closeGate?.future;
    if (closeFails) throw StateError('native: close failed');
  }

  final answers = <String>[];

  @override
  Future<void> handleAnswer(String sdp) async => answers.add(sdp);
}

/// A leg whose size change waits for the test.
class _CapLeg extends _Leg {
  final caps = <Completer<bool>>[];

  @override
  Future<bool> updateResolutionCap(int maxWidth, int maxHeight) {
    caps.add(Completer<bool>());
    return caps.last.future;
  }
}

/// A connection whose stats and close wait for the test.
class _GatePc extends Fake implements RTCPeerConnection {
  _GatePc(this.sender);
  final RTCRtpSender sender;
  Completer<void>? statsGate;
  Completer<void>? closeGate;
  int closing = 0;

  @override
  Function(RTCPeerConnectionState state)? onConnectionState;

  @override
  Function(RTCIceCandidate candidate)? onIceCandidate;

  @override
  Future<List<RTCRtpSender>> getSenders() async =>
      closing > 0 ? throw StateError('native: closed') : [sender];

  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async {
    await statsGate?.future;
    return [];
  }

  @override
  Future<void> close() async {
    closing++;
    await closeGate?.future;
  }

  @override
  Future<void> dispose() async {}
}

class _Vps extends ForwarderInfoNotifier {
  @override
  ForwarderInfo build() => const ForwarderInfo(peerId: 'fwd-vps', online: true);
}

class _Mesh extends VoiceChannelService {
  _Mesh() : super(localPeerId: 'me', iceServers: const {});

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
  _FakeWebRtc() : super(localPeerId: 'me', iceServers: const {});

  @override
  bool hasPeerChannel(String peerId) => false;
}

class _Api implements RustLibApi {
  int forwarderSignals = 0;

  /// Every call and forwarder signal type sent, in order.
  final signals = <String>[];

  /// Holds the Nth forwarder signal on [forwarderGate].
  int? gateForwarderSignal;
  Completer<void>? forwarderGate;

  @override
  dynamic noSuchMethod(Invocation invocation) {
    final name = invocation.memberName.toString();
    if (name.contains('SendSignal')) {
      final type = invocation.namedArguments[#signalType];
      if (type is String) signals.add(type);
    }
    if (name.contains('RelayOnly') || name.contains('Trusted')) return false;
    if (name.contains('ForwarderSendSignal')) {
      forwarderSignals++;
      final gate = forwarderGate;
      if (gate != null && forwarderSignals == gateForwarderSignal) {
        return gate.future;
      }
    }
    return Future<void>.value();
  }
}
