/// DM call share legs carry SFrame on every leg (R-ME-01): between two marking
/// builds each leg is sealed at both ends, beside a 0.15.0 peer each leg is
/// matched to what that build does, and a media rebuild keeps or restores it.
library;
// ignore_for_file: subtype_of_sealed_class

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
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/share_sframe.dart';
import 'package:hollow/src/core/services/share_sound.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() {
    RustLib.initMock(api: _Api());
    SoundService.enabled = false;
  });
  late _Wire wire;
  setUp(() {
    wire = _Wire();
    _Api.wire = wire;
    ShareCapture.debugRenderer = _Preview.new;
    ShareCapture.debugOpen = () async => _Capture('screen-1');
  });
  tearDown(() {
    ShareCapture.debugOpen = null;
    ShareCapture.debugRenderer = null;
    ShareCapture.ownShares.debugReset();
    CallNotifier.shareDecryptGrace = const Duration(seconds: 4);
  });

  group('between two marking builds', () {
    test('every leg of a share watched again is sealed at both ends, and a '
        'closed leg keeps no cryptor', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      for (var i = 0; i < 3; i++) {
        await b.call.watchRemoteScreenShare();
        await wire.flush();
        _expectSealed(a, b, sealed: true);
        await b.call.stopWatchingRemoteScreenShare();
        await wire.flush();
        expect(a.liveCryptors, isEmpty, reason: 'leg ${i + 1} closed');
        expect(b.liveCryptors, isEmpty, reason: 'leg ${i + 1} closed');
      }
      expect(a.legs.where((l) => l.role == 'out'), hasLength(3));
    });

    test('a share stopped and started again, and one offered again at a new '
        'size, stay sealed', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      _expectSealed(a, b, sealed: true);

      await a.call.stopScreenShare();
      await wire.flush();
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      _expectSealed(a, b, sealed: true);

      // Windows refuses a live cap change, so the sharer offers again.
      a.capRejects = true;
      await b.send('screen_watch', _watch(true, width: 1280, height: 720));
      await wire.flush();
      expect(a.legs.where((l) => l.role == 'out'), hasLength(3));
      _expectSealed(a, b, sealed: true);
      expect(a.liveCryptors, hasLength(1));
      expect(b.liveCryptors, hasLength(1));
    });

    test('each share offer names what its leg seals, and its descriptions '
        'carry the mark', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      final offer = wire.sent.lastWhere((m) => m.type == 'screen_offer');
      final answer = wire.sent.lastWhere((m) => m.type == 'screen_answer');
      final body = jsonDecode(offer.payload) as Map<String, dynamic>;
      expect(body.keys, unorderedEquals(['call_id', 'sdp']),
          reason: 'the node re-sends only these two');
      expect(body['sdp'] as String,
          contains('\r\ns=hollow-share-sframe1 seals=screen_video\r\n'));
      expect(shareSdpSeals(body['sdp'] as String), {'screen_video'});
      expect(
          sdpMarksShareSframe(
              (jsonDecode(answer.payload) as Map)['sdp'] as String),
          isTrue);
    });

    test('a media rebuild leaves the live shares sealed at both ends, on the '
        'same legs', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await b.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await a.call.watchRemoteScreenShare();
      await wire.flush();
      _expectSealed(a, b, sealed: true);
      _expectSealed(b, a, sealed: true);
      final legsBefore = a.legs.length + b.legs.length;

      await a.call.debugRebuildMediaSession();
      await wire.flush();
      expect(a.voice.rebuilds, 1);
      expect(b.voice.rebuilds, 1);
      a.connected();
      b.connected();
      await wire.flush();

      expect(a.legs.length + b.legs.length, legsBefore,
          reason: 'nothing to rebuild between marking builds');
      _expectSealed(a, b, sealed: true);
      _expectSealed(b, a, sealed: true);
    });

    test('a media rebuild keeps sealed a share we only watch', () async {
      final (a, b) = _newPair(wire);
      await b.share();
      await wire.flush();
      await a.call.watchRemoteScreenShare();
      await wire.flush();
      final legsBefore = a.legs.length + b.legs.length;
      await a.call.debugRebuildMediaSession();
      await wire.flush();
      a.connected();
      b.connected();
      await wire.flush();
      expect(a.legs.length + b.legs.length, legsBefore);
      _expectSealed(b, a, sealed: true);
    });

    test('a marking sharer\'s offer decides what its viewer opens', () async {
      final (a, o) = _oldPair(wire);
      o.statement = const [];
      await o.share();
      await wire.flush();
      await a.call.watchRemoteScreenShare();
      await wire.flush();
      _expectSealed(o, a, sealed: false);
      for (final sealed in [true, false, true]) {
        o.statement = sealed ? const ['screen_video'] : const [];
        await a.call.stopWatchingRemoteScreenShare();
        await wire.flush();
        await a.call.watchRemoteScreenShare();
        await wire.flush();
        _expectSealed(o, a, sealed: sealed);
      }
    });

    test('ending the call disposes every share cryptor', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await b.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await a.call.watchRemoteScreenShare();
      await wire.flush();
      expect(a.liveCryptors, hasLength(2));

      await a.call.endCall();
      await wire.flush();
      expect(a.liveCryptors, isEmpty);
      expect(b.liveCryptors, isEmpty);
      expect(a.factory.made, isNotEmpty);
      expect(a.factory.keys.disposed, isTrue,
          reason: 'the share cryptor service outlived the call');
      expect(b.factory.keys.disposed, isTrue);
    });

    test('a leg given up while it was built never drops the cryptor of the '
        'leg that replaced it', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      final gate = a.offerGate = Completer<void>();
      await b.call.watchRemoteScreenShare();
      final ask = wire.queue.removeAt(0);
      final first = a.receive(ask.from, ask.type, ask.payload);
      await pumpEventQueue();
      a.offerGate = null;
      // A new size the live sender refuses: offered again on a second leg.
      a.capRejects = true;
      await a.receive('bob', 'screen_watch', _watch(true, width: 1280, height: 720));
      gate.complete();
      await first;
      await wire.flush();
      expect(a.legs.first.closed, isTrue);
      _expectSealed(a, b, sealed: true);
    });

    test('a watched leg still closing never drops the decryptor of the leg '
        'that replaced it', () async {
      final (a, b) = _newPair(wire);
      a.capRejects = true;
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      final first = b.currentIn!;
      final gate = first.closeGate = Completer<void>();
      // Stop watching and watch again while the first leg is still closing:
      // the sharer, refusing a live cap change, offers a second leg.
      final stop = b.call.stopWatchingRemoteScreenShare();
      await pumpEventQueue();
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      final second = b.currentIn!;
      expect(second, isNot(same(first)));
      expect(b.factory.opens(second.receiver), isTrue);
      gate.complete();
      await stop;
      await pumpEventQueue();
      expect(b.factory.opens(second.receiver), isTrue,
          reason: 'the first leg\'s close dropped the second leg\'s decryptor');
    });

    test('a media rebuild before the viewer\'s answer arrives keeps sealed '
        'the leg it is waiting to decrypt', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      final held = await _holdNext(wire, to: 'alice', type: 'screen_answer');
      // The call link fails while bob's answer is still on its way.
      await a.call.debugRebuildMediaSession();
      wire.queue.insert(0, held);
      await wire.flush();
      // Before the rebuilt voice session connects (it may never).
      _expectSealed(a, b, sealed: true);
      final legsBefore = a.legs.length + b.legs.length;
      a.connected();
      b.connected();
      await wire.flush();
      expect(a.legs.length + b.legs.length, legsBefore,
          reason: 'its answer said it marks: nothing to offer again');
      _expectSealed(a, b, sealed: true);
    });

    test('a late answer for an earlier leg never lands on the leg that '
        'replaced it', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      final held = await _holdNext(wire, to: 'alice', type: 'screen_answer');
      // A new size the live sender refuses: offered again on a second leg.
      a.capRejects = true;
      await b.send('screen_watch', _watch(true, width: 1280, height: 720));
      await wire.flush();
      wire.queue.add(held);
      await wire.flush();
      final out = a.currentOut!;
      expect(a.legs.first.closed, isTrue);
      expect(out.answers, hasLength(1),
          reason: 'the first leg\'s answer landed on the second');
      expect(shareSdpAnsweredLeg(out.answers.single), out.offerId);
      _expectSealed(a, b, sealed: true);
    });

    test('a leg still sealing as the call ends makes no share cryptors that '
        'outlive it', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      int keyed() =>
          a.factory.calls.where((c) => c == 'setSharedKey:0').length;
      final before = keyed();
      a.capRejects = true;
      final gate = sendersGate = Completer<void>();
      final pending = a.receive(
          'bob', 'screen_watch', _watch(true, width: 1280, height: 720));
      await pumpEventQueue();
      sendersGate = null;
      // The leg resumes while the call's end disposes its share cryptors.
      a.factory.keys.onDispose = () {
        if (!gate.isCompleted) gate.complete();
      };
      await a.call.endCall();
      await pending;
      await pumpEventQueue();
      a.factory.keys.onDispose = null;
      expect(a.call.state.status, CallStatus.idle);
      expect(keyed() - before, 0,
          reason: 'a share cryptor service was keyed after the call ended');
      // The next call, under another key.
      // ignore: invalid_use_of_protected_member, invalid_use_of_visible_for_testing_member
      a.call.state = CallState(
          status: CallStatus.active,
          peerId: 'bob',
          callId: 'c2',
          direction: CallDirection.outgoing,
          sframeKey: 'bb' * 32);
      await a.share();
      await a.receive('bob', 'screen_watch', jsonEncode({
        'call_id': 'c2',
        'want': true,
        'viewer_width': 1920,
        'viewer_height': 1080,
      }));
      await pumpEventQueue();
      expect(
          wire.sent.where((m) =>
              m.type == 'screen_offer' &&
              (jsonDecode(m.payload) as Map)['call_id'] == 'c2'),
          isNotEmpty);
      expect(a.factory.keys.slots[0]!.first, 0xbb,
          reason: 'the next call\'s share is sealed under the ended call\'s '
              'key');
    });

    test('a connection listing a sender twice, a second sender of a kind, or '
        'one without a track, still has every sending sender sealed',
        () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      a.extraFor = (leg) => [
            _Sender(trackless: true),
            _Sender(id: leg.sender.senderId),
            _Sender(),
          ];
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      expect(wire.sent.where((m) => m.type == 'screen_offer'), hasLength(1));
      _expectSealed(a, b, sealed: true);
      final out = a.currentOut!;
      expect(a.factory.seals(out.extraSenders.last), isTrue,
          reason: 'the second sender of the kind goes out unsealed');
      expect(out.extraSenders.where(a.factory.seals), hasLength(1),
          reason: 'one native sender, one cryptor; none without a track');
    });

    test('a connection listing a receiver twice, a second receiver of a '
        'kind, or one without a track, still has every receiver with a track '
        'opened', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      b.extraReceiversFor = (leg) => [
            _Receiver(trackless: true),
            _Receiver(id: leg.receiver.receiverId),
            _Receiver(),
          ];
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      expect(wire.sent.where((m) => m.type == 'screen_answer'), hasLength(1));
      _expectSealed(a, b, sealed: true);
      final inc = b.currentIn!;
      expect(b.factory.opens(inc.extraReceivers.last), isTrue);
      expect(inc.extraReceivers.where(b.factory.opens), hasLength(1),
          reason: 'one native receiver, one decryptor');
    });

    test('a share in another call is never sealed under the earlier call\'s '
        'key', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      // A new call id with no end seen for the first (state moved on).
      // ignore: invalid_use_of_protected_member, invalid_use_of_visible_for_testing_member
      a.call.state = a.call.state.copyWith(callId: 'c2', sframeKey: 'bb' * 32);
      a.capRejects = true;
      await a.receive('bob', 'screen_watch', jsonEncode({
        'call_id': 'c2',
        'want': true,
        'viewer_width': 1280,
        'viewer_height': 720,
      }));
      await pumpEventQueue();
      expect(a.factory.keys.slots[0]!.first, 0xbb,
          reason: 'the leg is sealed by the earlier call\'s service');
    });

    test('a viewer that cannot open a sealed leg does not answer it',
        () async {
      final (a, b) = _newPair(wire);
      b.factory.failReceivers = true;
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      expect(wire.sent.where((m) => m.type == 'screen_offer'), hasLength(1));
      expect(wire.sent.where((m) => m.type == 'screen_answer'), isEmpty);
      expect(b.legs.single.closed, isTrue);
    });
  });

  group('beside a 0.15.0 peer', () {
    test('watching our share: its first leg is sealed at both ends, a later '
        'leg at neither', () async {
      final (a, o) = _oldPair(wire);
      await a.share();
      await wire.flush();
      await o.watch();
      await wire.flush();
      _expectSealed(a, o, sealed: true);
      for (var i = 0; i < 2; i++) {
        await o.unwatch();
        await wire.flush();
        await o.watch();
        await wire.flush();
        _expectSealed(a, o, sealed: false);
      }
      // A new size offered again: still what the old build does.
      a.capRejects = true;
      await o.send('screen_watch', _watch(true, width: 1280, height: 720));
      await wire.flush();
      _expectSealed(a, o, sealed: false);
      // Stopped and started: the old build still holds its first decryptor.
      await a.call.stopScreenShare();
      await wire.flush();
      await a.share();
      await wire.flush();
      await o.watch();
      await wire.flush();
      _expectSealed(a, o, sealed: false);
    });

    test('sharing to us: its first leg is sealed at both ends, a later leg at '
        'neither', () async {
      final (a, o) = _oldPair(wire);
      await o.share();
      await wire.flush();
      await a.call.watchRemoteScreenShare();
      await wire.flush();
      _expectSealed(o, a, sealed: true);
      for (var i = 0; i < 2; i++) {
        await a.call.stopWatchingRemoteScreenShare();
        await wire.flush();
        await a.call.watchRemoteScreenShare();
        await wire.flush();
        _expectSealed(o, a, sealed: false);
      }
    });

    test('its answers, which name no leg, still land', () async {
      final (a, o) = _oldPair(wire);
      await a.share();
      await wire.flush();
      await o.watch();
      await wire.flush();
      expect(a.currentOut!.answers, hasLength(1));
      expect(shareSdpAnsweredLeg(a.currentOut!.answers.single), isNull);
    });

    test('a media rebuild we start while its first answer is on its way: '
        'the share is offered again, sealed at both ends', () async {
      final (a, o) = _oldPair(wire);
      await a.share();
      await wire.flush();
      await o.watch();
      final held = await _holdNext(wire, to: 'alice', type: 'screen_answer');
      await a.call.debugRebuildMediaSession();
      // It answered before our media_restart reached it: that decryptor died
      // with its voice session.
      wire.queue.insert(0, held);
      await wire.flush();
      a.connected();
      await wire.flush();
      expect(a.legs.where((l) => l.role == 'out'), hasLength(2));
      _expectSealed(a, o, sealed: true);
    });

    test('a media rebuild we start while its first offer is on its way: '
        'the share is watched again, opened at both ends', () async {
      final (a, o) = _oldPair(wire);
      await o.share();
      await wire.flush();
      await a.call.watchRemoteScreenShare();
      final held = await _holdNext(wire, to: 'alice', type: 'screen_offer');
      await a.call.debugRebuildMediaSession();
      // It sealed that leg before our media_restart reached it: that
      // encryptor died with its voice session.
      wire.queue.insert(0, held);
      await wire.flush();
      a.connected();
      await wire.flush();
      _expectSealed(o, a, sealed: true);
      // It holds the encryptor of that fresh leg, so its next leg goes
      // unsealed, and ours follows.
      await a.call.stopWatchingRemoteScreenShare();
      await wire.flush();
      await a.call.watchRemoteScreenShare();
      await wire.flush();
      _expectSealed(o, a, sealed: false);
    });

    test('a late answer from its connection before our media rebuild ends '
        'nothing: an offer it sealed before the rebuild still does not count',
        () async {
      final (a, o) = _oldPair(wire);
      // Its voice connection as we know it before the rebuild.
      await o.send(
          'sdp_answer', jsonEncode({'call_id': 'c1', 'sdp': _sdp('voice-1')}));
      await o.share();
      await wire.flush();
      await a.call.watchRemoteScreenShare();
      final held = await _holdNext(wire, to: 'alice', type: 'screen_offer');
      await a.call.debugRebuildMediaSession();
      // It answered a renegotiation of the old connection, then sealed that
      // leg, both before our media_restart reached it.
      wire.queue.insertAll(0, [
        (
          from: 'bob',
          to: 'alice',
          type: 'sdp_answer',
          payload: jsonEncode({'call_id': 'c1', 'sdp': _sdp('voice-1')}),
        ),
        held,
      ]);
      await wire.flush();
      a.connected();
      await wire.flush();
      _expectSealed(o, a, sealed: true);
    });

    test('an offer it sealed after answering our media rebuild counts, though '
        'we had not watched since', () async {
      final (a, o) = _oldPair(wire);
      await o.share();
      await wire.flush();
      await a.call.watchRemoteScreenShare();
      await wire.flush();
      _expectSealed(o, a, sealed: true);
      // Its share ends while we watch: our watch goes, its wish to show us
      // the next one stays.
      o.sharing = false;
      await o._out?.close();
      await o.send('screen_state',
          jsonEncode({'call_id': 'c1', 'enabled': false}));
      await wire.flush();
      await a.call.debugRebuildMediaSession();
      await wire.flush();
      a.connected();
      await wire.flush();
      // It shares again and offers at once, sealed by its rebuilt session,
      // long after it answered our rebuild.
      await o.share();
      await o._offer();
      await wire.flush();
      await a.call.watchRemoteScreenShare();
      await wire.flush();
      _expectSealed(o, a, sealed: false);
    });

    test('a media rebuild that drops the decryptor of the share we watch '
        'also drops its pending re-watch', () async {
      CallNotifier.shareDecryptGrace = const Duration(milliseconds: 20);
      final (a, o) = _oldPair(wire);
      await o.share();
      await wire.flush();
      await a.call.watchRemoteScreenShare();
      await wire.flush();
      final first = a.currentIn!;
      final rx = a.factory.made
          .lastWhere((c) => identical(c.receiver, first.receiver));
      rx.onFrameCryptorStateChanged
          ?.call('x', FrameCryptorState.FrameCryptorStateDecryptionFailed);
      await a.call.debugRebuildMediaSession();
      await wire.flush();
      int watches() => wire.sent
          .where((m) => m.from == 'alice' && m.type == 'screen_watch')
          .length;
      final before = watches();
      await Future<void>.delayed(const Duration(milliseconds: 60));
      await wire.flush();
      expect(watches(), before,
          reason: 'a re-watch fired for a decryptor the rebuild dropped');
      expect(a.currentIn, same(first));
    });

    test('an offer it sealed reaches us after we stopped watching: the next '
        'leg still matches', () async {
      final (a, o) = _oldPair(wire);
      await o.share();
      await wire.flush();
      await a.call.watchRemoteScreenShare();
      await a.call.stopWatchingRemoteScreenShare();
      await wire.flush();
      await a.call.watchRemoteScreenShare();
      await wire.flush();
      _expectSealed(o, a, sealed: false);
    });

    for (final initiator in ['we', 'it']) {
      test('after a media rebuild $initiator started, the live legs are '
          'offered and watched again, sealed afresh', () async {
        final (a, o) = _oldPair(wire);
        await a.share();
        await o.share();
        await wire.flush();
        await o.watch();
        await a.call.watchRemoteScreenShare();
        await wire.flush();
        _expectSealed(a, o, sealed: true);
        _expectSealed(o, a, sealed: true);

        if (initiator == 'we') {
          await a.call.debugRebuildMediaSession();
        } else {
          await o.rebuild();
        }
        await wire.flush();
        // Its share cryptors died with its voice session; ours follow.
        _expectSealed(a, o, sealed: false);
        _expectSealed(o, a, sealed: false);
        a.connected();
        await wire.flush();
        _expectSealed(a, o, sealed: true);
        _expectSealed(o, a, sealed: true);
        // It holds the decryptor of that fresh leg again, so the next leg
        // goes unsealed, as it does.
        await o.unwatch();
        await wire.flush();
        await o.watch();
        await wire.flush();
        _expectSealed(a, o, sealed: false);
      });
    }
  });

  group('fails closed and heals', () {
    test('a share cryptor that cannot be made keeps the leg unoffered',
        () async {
      final (a, b) = _newPair(wire);
      a.factory.failSenders = true;
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      expect(wire.sent.where((m) => m.type == 'screen_offer'), isEmpty);
      expect(a.legs.single.closed, isTrue);
    });

    test('a watched leg that keeps failing to decrypt is watched again',
        () async {
      CallNotifier.shareDecryptGrace = const Duration(milliseconds: 20);
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      final first = b.currentIn!;
      final rx = b.factory.made.lastWhere((c) => identical(c.receiver,
          first.receiver));
      rx.onFrameCryptorStateChanged
          ?.call('x', FrameCryptorState.FrameCryptorStateDecryptionFailed);
      await Future<void>.delayed(const Duration(milliseconds: 60));
      await wire.flush();
      expect(b.currentIn, isNot(same(first)));
      _expectSealed(a, b, sealed: true);
    });

    test('#202: a watched leg that is connected, fed and black is watched '
        'again', () async {
      final (a, b) = _newPair(wire);
      await a.share();
      await wire.flush();
      await b.call.watchRemoteScreenShare();
      await wire.flush();
      final first = b.currentIn!;
      expect(first.onBlind, isNotNull);
      first.onBlind!('400 KiB arrived in 8s, no video packet read');
      await wire.flush();
      expect(b.currentIn, isNot(same(first)));
      _expectSealed(a, b, sealed: true);
    });
  });
}

String _watch(bool want, {int width = 1920, int height = 1080}) => jsonEncode({
      'call_id': 'c1',
      'want': want,
      'viewer_width': width,
      'viewer_height': height,
    });

/// Delivers the wire's messages until the next [type] to [to], which it takes
/// off the wire undelivered.
Future<_Msg> _holdNext(_Wire wire,
    {required String to, required String type}) async {
  for (var i = 0; i < 200; i++) {
    await pumpEventQueue();
    if (wire.queue.isEmpty) continue;
    final m = wire.queue.removeAt(0);
    if (m.to == to && m.type == type) return m;
    await wire.peers[m.to]!.receive(m.from, m.type, m.payload);
  }
  throw StateError('no $type to $to');
}

/// The sharer's live leg and the viewer's are one leg, and both ends agree.
void _expectSealed(_Peer sharer, _Peer viewer, {required bool sealed}) {
  final out = sharer.currentOut;
  final inc = viewer.currentIn;
  expect(out, isNotNull, reason: '${sharer.id} has no live leg');
  expect(inc, isNotNull, reason: '${viewer.id} has no live leg');
  expect(inc!.handled, contains(out!.offerId),
      reason: 'the two ends hold different legs');
  expect(sharer.factory.seals(out.sender), sealed,
      reason: '${sharer.id} sends ${sealed ? 'unsealed' : 'sealed'}');
  expect(viewer.factory.opens(inc.receiver), sealed,
      reason: '${viewer.id} ${sealed ? 'cannot open' : 'opens'} the leg');
}

void _expectNoNativeCrash(List<_Peer> peers) {
  for (final p in peers) {
    expect(p.factory.nativeCrashes, isEmpty,
        reason: '${p.id} made a cryptor native cannot make (the app crashes)');
  }
}

(_NewSide, _NewSide) _newPair(_Wire wire) {
  final a = _NewSide('alice', 'bob', wire);
  final b = _NewSide('bob', 'alice', wire);
  addTearDown(a.dispose);
  addTearDown(b.dispose);
  addTearDown(() => _expectNoNativeCrash([a, b]));
  return (a, b);
}

(_NewSide, _OldSide) _oldPair(_Wire wire) {
  final a = _NewSide('alice', 'bob', wire);
  final o = _OldSide('bob', 'alice', wire);
  addTearDown(a.dispose);
  addTearDown(() => _expectNoNativeCrash([a, o]));
  return (a, o);
}

const _key = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';

typedef _Msg = ({String from, String to, String type, String payload});

class _Wire {
  final peers = <String, _Peer>{};
  final queue = <_Msg>[];
  final sent = <_Msg>[];

  void post(String to, String type, String payload) {
    final from = peers.keys.firstWhere((k) => k != to);
    sent.add((from: from, to: to, type: type, payload: payload));
    queue.add((from: from, to: to, type: type, payload: _asNodeSends(type, payload)));
  }

  /// The node parses a share description into `CallScreenOffer`/`Answer` and
  /// hands the far side only these two fields (`voice_handler.rs`).
  static String _asNodeSends(String type, String payload) {
    if (type != 'screen_offer' && type != 'screen_answer') return payload;
    final v = jsonDecode(payload) as Map<String, dynamic>;
    return jsonEncode({'call_id': v['call_id'], 'sdp': v['sdp']});
  }

  Future<void> flush() async {
    for (var round = 0; round < 50; round++) {
      await pumpEventQueue();
      if (queue.isEmpty) return;
      while (queue.isNotEmpty) {
        final m = queue.removeAt(0);
        await peers[m.to]!.receive(m.from, m.type, m.payload);
      }
    }
  }
}

abstract class _Peer {
  String get id;
  FakeFrameCryptorFactory get factory;
  List<_Leg> get legs;
  Future<void> receive(String from, String type, String payload);

  _Leg? get currentOut => legs
      .where((l) => l.role == 'out' && !l.closed)
      .fold<_Leg?>(null, (_, l) => l);
  _Leg? get currentIn => legs
      .where((l) => l.role == 'in' && !l.closed)
      .fold<_Leg?>(null, (_, l) => l);

  Iterable<FakeFrameCryptor> get liveCryptors =>
      factory.made.where((c) => !c.disposed);
}

/// This build, as production runs it.
class _NewSide extends _Peer {
  _NewSide(this.id, String peer, this.wire) {
    wire.peers[id] = this;
    // The voice session's cryptors come from their own native side.
    voice = _Voice(id, FakeFrameCryptorFactory());
    container = ProviderContainer(overrides: [
      callProvider.overrideWith(() => _InCall(peer, voice)),
      deviceLinkProvider.overrideWith(_Links.new),
      webRtcProvider.overrideWith(_Dc.new),
      audioInputDeviceProvider.overrideWith(_NoInput.new),
      audioOutputDeviceProvider.overrideWith(_NoOutput.new),
    ]);
    call = container.read(callProvider.notifier)
      ..debugDmShareLegFactory = _newLeg
      ..debugShareCryptorFactory = factory;
  }

  @override
  final String id;
  final _Wire wire;
  @override
  final factory = FakeFrameCryptorFactory();
  @override
  final legs = <_Leg>[];
  late final _Voice voice;
  late final ProviderContainer container;
  late final CallNotifier call;
  bool capRejects = false;

  /// Set: the next leg's offer waits for it.
  Completer<void>? offerGate;

  /// Set: what each new leg's connection lists after its sender.
  List<RTCRtpSender> Function(_Leg leg)? extraFor;
  List<RTCRtpReceiver> Function(_Leg leg)? extraReceiversFor;

  ScreenShareService _newLeg() {
    final leg = _Leg(id, legs.length, () => !capRejects)..gate = offerGate;
    leg.extraSenders.addAll(extraFor?.call(leg) ?? const []);
    leg.extraReceivers.addAll(extraReceiversFor?.call(leg) ?? const []);
    legs.add(leg);
    return leg;
  }

  Future<void> share() => call.startScreenShare(
      sourceId: 'screen:0', width: 1920, height: 1080, fps: 30);

  Future<void> send(String type, String payload) async =>
      wire.post(id == 'alice' ? 'bob' : 'alice', type, payload);

  void connected() => voice.onConnected?.call(id == 'alice' ? 'bob' : 'alice');

  @override
  Future<void> receive(String from, String type, String payload) =>
      call.handleCallSignal(from, type, payload);

  void dispose() => container.dispose();
}

/// A 0.15.0 build's DM share, as `call_provider.dart` had it: one cryptor
/// service per voice session, a share cryptor bound before the offer or the
/// answer and never dropped, so each kind is sealed on its first leg only.
class _OldSide extends _Peer {
  _OldSide(this.id, this.peer, this.wire) {
    wire.peers[id] = this;
    fc = _newService();
  }

  @override
  final String id;
  final String peer;
  final _Wire wire;
  @override
  final factory = FakeFrameCryptorFactory();
  @override
  final legs = <_Leg>[];
  late Future<FrameCryptorService> fc;
  bool sharing = false;
  bool watching = false;
  bool peerWants = false;

  Future<FrameCryptorService> _newService() async {
    final s = FrameCryptorService(factory: factory);
    await s.init();
    await s.rotateKey(0, Uint8List(32));
    return s;
  }

  _Leg? _out;
  _Leg? _in;

  Future<void> send(String type, String payload) async =>
      wire.post(peer, type, payload);

  Future<void> share() async {
    sharing = true;
    await send('screen_state',
        jsonEncode({'call_id': 'c1', 'enabled': true, 'quality': '1080p30'}));
  }

  Future<void> watch() async {
    watching = true;
    await send('screen_watch', _watch(true));
  }

  Future<void> unwatch() async {
    watching = false;
    await _in?.close();
    _in = null;
    await send('screen_watch', _watch(false));
  }

  /// Its media rebuild: the one cryptor service goes, share cryptors with it.
  Future<void> rebuild() async {
    await send('media_restart', 'c1');
    await (await fc).dispose();
    fc = _newService();
    await send('sdp_offer', jsonEncode({'call_id': 'c1', 'sdp': 'v=0'}));
  }

  /// Set: it shares as a marking build would, sealing a leg only when this
  /// names a kind, and saying so in the offer.
  List<String>? statement;

  Future<void> _offer() async {
    await _out?.close();
    final leg = _out = _Leg(id, legs.length, () => false);
    legs.add(leg);
    final sdp = await leg.createOfferFromStream(_Capture('old'));
    final said = statement;
    if (said != null) {
      if (said.isNotEmpty) {
        await (await fc).enableForSender('screen:$peer/${leg.n}', leg.sender,
            kind: 'screen_video');
      }
      await send('screen_offer',
          jsonEncode({'call_id': 'c1', 'sdp': markShareSeals(sdp, said)}));
      return;
    }
    await (await fc)
        .enableForSender('screen:$peer', leg.sender, kind: 'screen_video');
    await send('screen_offer', jsonEncode({'call_id': 'c1', 'sdp': sdp}));
  }

  @override
  Future<void> receive(String from, String type, String payload) async {
    switch (type) {
      case 'screen_watch':
        final want = (jsonDecode(payload) as Map)['want'] as bool;
        peerWants = want;
        if (!want) {
          await _out?.close();
          _out = null;
        } else if (sharing) {
          await _offer();
        }
      case 'screen_offer':
        if (!watching) return;
        await _in?.close();
        final leg = _in = _Leg(id, legs.length, () => true);
        legs.add(leg);
        final answer = await leg
            .handleOffer((jsonDecode(payload) as Map)['sdp'] as String);
        await (await fc).enableForReceiver('screen:$peer', leg.receiver,
            kind: 'screen_video');
        await send('screen_answer', jsonEncode({'call_id': 'c1', 'sdp': answer}));
      case 'screen_state':
        if ((jsonDecode(payload) as Map)['enabled'] == false) {
          await _in?.close();
          _in = null;
          watching = false;
        }
      case 'media_restart':
        await (await fc).dispose();
        fc = _newService();
      case 'sdp_offer':
        await send('sdp_answer', jsonEncode({'call_id': 'c1', 'sdp': 'v=0'}));
    }
  }
}

String _sdp(String id) => 'v=0\r\no=- $id 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\n'
    'm=video 9 UDP/TLS/RTP/SAVPF 96\r\n';

class _Leg extends ScreenShareService {
  _Leg(this.owner, this.n, this.capOk)
      : super(localPeerId: owner, iceServers: const {});
  final String owner;
  final int n;
  final bool Function() capOk;
  final sender = _Sender();
  final receiver = _Receiver();
  late final _Pc fakePc =
      _Pc(sender, receiver, extraSenders, extraReceivers);

  /// More senders and receivers the connection lists after its own.
  final extraSenders = <RTCRtpSender>[];
  final extraReceivers = <RTCRtpReceiver>[];
  @override
  RTCPeerConnection? get pc => fakePc;
  String? role;
  String get offerId => 'offer-$owner-$n';
  String handled = '';
  bool closed = false;
  Completer<void>? gate;
  Completer<void>? closeGate;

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
    role = 'out';
    await gate?.future;
    return _sdp(offerId);
  }

  @override
  Future<String> handleOffer(String sdp, {ShareSoundHearing? sound}) async {
    role = 'in';
    handled = sdp;
    return _sdp('answer-$owner-$n');
  }

  /// Every answer applied to this leg.
  final answers = <String>[];

  @override
  Future<void> handleAnswer(String sdp) async => answers.add(sdp);

  @override
  Future<bool> updateResolutionCap(int maxWidth, int maxHeight) async =>
      capOk();

  @override
  Future<bool> replaceCaptureStream(MediaStream stream) async => true;

  @override
  Future<void> close() async {
    closed = true;
    await super.close();
    await closeGate?.future;
  }
}

/// A share leg's sender; [trackless] = one listed with no track, as Windows
/// libwebrtc lists beside the screen's own.
class _Sender extends Fake implements RTCRtpSender {
  _Sender({String? id, bool trackless = false})
      : senderId = id ?? 'share-tx-${n++}',
        track = trackless ? null : _Track('screen');
  static int n = 0;
  @override
  final String senderId;
  @override
  final MediaStreamTrack? track;
}

class _Receiver extends Fake implements RTCRtpReceiver {
  _Receiver({String? id, bool trackless = false})
      : receiverId = id ?? 'share-rx-${n++}',
        track = trackless ? null : _Track('screen');
  static int n = 0;
  @override
  final String receiverId;
  @override
  final MediaStreamTrack? track;
}

/// Set: every share leg's sender lookup waits for it.
Completer<void>? sendersGate;

class _Pc extends Fake implements RTCPeerConnection {
  _Pc(this.s, this.r, this.extra, this.extraR);
  final RTCRtpSender s;
  final RTCRtpReceiver r;
  final List<RTCRtpSender> extra;
  final List<RTCRtpReceiver> extraR;
  @override
  Future<List<RTCRtpSender>> getSenders() async {
    final g = sendersGate;
    if (g != null) await g.future;
    return [s, ...extra];
  }
  @override
  Future<List<RTCRtpReceiver>> getReceivers() async => [r, ...extraR];
  @override
  Future<void> close() async {}
  @override
  Future<void> dispose() async {}
}

class _InCall extends CallNotifier {
  _InCall(this.peer, this.voice);
  final String peer;
  final _Voice voice;
  @override
  CallState build() => CallState(
        status: CallStatus.active,
        peerId: peer,
        callId: 'c1',
        direction: CallDirection.outgoing,
        sframeKey: _key,
      );
  @override
  VoiceService createVoiceService() => voice;
}

/// The voice session: no native media, but a media rebuild replaces its
/// cryptor service as the real one does.
class _Voice extends VoiceService {
  _Voice(String id, this.factory) : super(localPeerId: id);
  final FakeFrameCryptorFactory factory;
  FrameCryptorService? fc;
  int rebuilds = 0;
  @override
  FrameCryptorService? get frameCryptor => fc;

  Future<void> _teardown() async {
    await fc?.dispose();
    fc = null;
  }

  @override
  Future<String> createOffer(String peerId, String callId,
      {bool withVideo = false}) async {
    rebuilds++;
    await _teardown();
    return 'v=0';
  }

  @override
  Future<String> handleOffer(String peerId, String callId, String sdp,
      {bool withVideo = false}) async {
    rebuilds++;
    await _teardown();
    return 'v=0';
  }

  @override
  Future<void> handleAnswer(String sdp) async {}

  @override
  Future<void> setSframeKey(String peerId, Uint8List key) async {
    final s = fc ??= FrameCryptorService(factory: factory);
    await s.init();
    await s.rotateKey(0, key);
  }

  @override
  Future<void> endCall() => _teardown();
  @override
  void setMuted(bool muted, {bool force = false}) {}
  @override
  Future<bool> updateVoiceChain(VoiceChainSettings settings) async => false;
  @override
  Future<void> setAudioOutputDevice(String? deviceId) async {}
}

class _Track implements MediaStreamTrack {
  _Track(this.id);
  @override
  final String id;
  @override
  String get kind => 'video';
  @override
  bool? get muted => false;
  @override
  Future<void> stop() async {}
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Capture extends MediaStream {
  _Capture(String trackId) : super('capture-$trackId', 'local') {
    track = _Track(trackId);
  }
  late final _Track track;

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

class _Preview extends RTCVideoRenderer {
  @override
  Future<void> initialize() async {}
  @override
  set srcObject(MediaStream? stream) {}
}

class _Links extends DeviceLinkNotifier {
  @override
  DeviceLinkState build() => const DeviceLinkState(links: {});
}

class _Dc extends WebRtcNotifier {
  final fake = _FakeWebRtc();
  @override
  WebRtcService get service => fake;
}

class _FakeWebRtc extends WebRtcService {
  _FakeWebRtc() : super(localPeerId: 'me-device', iceServers: const {});
  @override
  bool hasPeerChannel(String peerId) => true;
  @override
  Future<void> connectToPeer(String peerId) async {}
  @override
  void sendScreenAudio(String peerId, Uint8List payload) {}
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
  static _Wire? wire;

  @override
  Future<void> crateApiNetworkCallSendSignal({
    required String peerId,
    required String signalType,
    required String payload,
  }) async =>
      wire?.post(peerId, signalType, payload);

  @override
  bool crateApiNetworkPeerLegRelayOnly({
    required String localMaster,
    required String peerId,
  }) =>
      false;

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
