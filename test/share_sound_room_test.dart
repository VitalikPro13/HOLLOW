/// A voice room share whose sound is a track (R-ME-02, R-ME-19), both ends with
/// their real services: every watcher hears it once, on the track or over the
/// data channel, whatever the other end runs and whatever fails on the way.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/forwarder_info_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/remote_audio_guard.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/share_audio_level.dart';
import 'package:hollow/src/core/services/share_sframe.dart';
import 'package:hollow/src/core/services/share_sound.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/share_pair.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() {
    RustLib.initMock(api: _Api());
    SoundService.enabled = false;
  });
  final log = <String>[];
  final sounds = <FakeShareSound>[];
  useSharePair(log, sounds: sounds);
  late _Room room;
  setUp(() {
    room = _Api.room = _Room(log);
    _Api.restricted = false;
  });
  tearDown(() {
    ShareCapture.debugOpen = null;
    ShareCapture.ownShares.debugReset();
  });

  test('between two such apps it plays on the leg, sealed, and only there',
      () async {
    final a = await room.sharer('alice'), b = await room.member('bob');
    await b.watch('alice');
    expect(b.hears(a), {'track'});
    final offer = room.sdps('screen_offer').single;
    expect(shareSdpSeals(offer), {'screen_video', 'screen_audio'});
    expect(sections(offer), ['video sendonly', 'audio sendonly']);
    expect(a.sealed('screen:bob'), {'screen_video', 'screen_audio'});
    expect(a.vc.shareAudioTargets, isEmpty, reason: 'we send it once');
    expect(b.vc.acceptsShareAudioFrom('alice'), isFalse,
        reason: 'and it would not be played twice');
    await b.run(() => b.vc.stopWatchingScreenShare('alice'));
    await room.flush();
    expect(b.hears(a), isEmpty);
    expect(b.pcs.last.loudest, 0);
  });

  test('an app without the track is offered what 0.15.2 offers, and hears the '
      'data channel', () async {
    final a = await room.sharer('alice');
    final b = await room.member('bob')..old = true;
    await b.watch('alice');
    expect(b.hears(a), {'channel'});
    final offer = room.sdps('screen_offer').single;
    expect(sections(offer), ['video sendonly']);
    expect(offer, contains('\r\ns=$kShareSframeMark\r\n'));
  });

  test('in one share each watcher hears it once, on the way it can', () async {
    final a = await room.sharer('alice');
    final b = await room.member('bob'), c = await room.member('carol')
      ..old = true;
    await b.watch('alice');
    await c.watch('alice');
    expect(b.hears(a), {'track'});
    expect(c.hears(a), {'channel'});
    await b.run(() => b.vc.stopWatchingScreenShare('alice'));
    await room.flush();
    expect(c.hears(a), {'channel'});
  });

  test('a sharer without the track is heard over the data channel', () async {
    final b = await room.member('bob');
    ShareSoundSupport.debugOverride = false;
    final a = await room.sharer('alice');
    ShareSoundSupport.debugOverride = true;
    await b.watch('alice');
    expect(sounds, isEmpty);
    expect(b.hears(a), {'channel'});
  });

  group('no sound leaves or enters unsealed', () {
    test('a sharer without a room key offers none', () async {
      final a = await room.sharer('alice', keyed: false);
      final b = await room.member('bob');
      await b.watch('alice');
      expect(sections(room.sdps('screen_offer').single), ['video sendonly']);
      expect(b.hears(a), {'channel'});
    });

    test('a viewer without a room key takes none', () async {
      final a = await room.sharer('alice');
      final b = await room.member('bob', keyed: false);
      await b.watch('alice');
      expect(b.hears(a), {'channel'});
      expect(a.vc.debugDirectLeg('bob')!.carriesSound, isFalse);
    });

    test('a viewer takes none whose sharer does not say it is sealed',
        () async {
      final a = await room.sharer('alice');
      final b = await room.member('bob');
      room.rewrite = (m) => m.type != 'screen_offer'
          ? m.payload
          : m.payload.replaceFirst('screen_video,screen_audio', 'screen_video');
      await b.watch('alice');
      expect(b.pcs.single.playing, isEmpty);
      expect(b.hears(a), {'channel'});
    });

    test('a leg whose sound cannot be sealed is not offered', () async {
      final a = await room.sharer('alice');
      final b = await room.member('bob');
      a.factory.failSender = (s) => s.track?.kind == 'audio';
      await expectLater(b.watch('alice'), throwsStateError);
      expect(room.sdps('screen_offer'), isEmpty);
      expect(a.pcs.single.closed, isTrue);
    });

    test('nor one whose sound nobody sealed', () async {
      await room.sharer('alice');
      final b = await room.member('bob');
      SharePc.hideSoundSender = true;
      await expectLater(b.watch('alice'), throwsStateError);
      expect(room.sdps('screen_offer'), isEmpty);
    });

    test('a leg that brings someone else\'s share opens none', () async {
      await room.sharer('alice');
      final b = await room.member('bob'), m = await room.member('mallory');
      final p = SharePc('far', log);
      await p.addTransceiver(
          track: FakeJsepTrack('s'),
          init: RTCRtpTransceiverInit(direction: TransceiverDirection.SendOnly));
      final sdp = (await p.createOffer(const {'mandatory': {}})).sdp!;
      room.hold = true;
      await b.vc.watchScreenShare('alice');
      await b.vc.handleSignal(
          m.id,
          'screen_offer',
          jsonEncode({
            'sdp': markShareSeals(sdp, ['screen_audio']),
            'origin': {'peer': 'alice', 'kind': 'screen', 'stream': 's'},
          }),
          'srv',
          'vc');
      expect(b.pcs.single.playing, isEmpty);
    });
  });

  group('when the capture helper quits', () {
    test('each viewer on the track goes over to the data channel', () async {
      final a = await room.sharer('alice');
      final b = await room.member('bob'), c = await room.member('carol')
        ..old = true;
      await b.watch('alice');
      await c.watch('alice');
      await a.act(sounds.single.quit);
      await room.flush();
      expect(b.hears(a), {'channel'});
      expect(c.hears(a), {'channel'});
      expect(b.pcs, hasLength(2), reason: 'offered again without the section');
      expect(c.pcs, hasLength(1), reason: 'never on it: not disturbed');
      expect(log.indexOf('sound dispose'),
          greaterThan(log.indexOf('alice0 close')));

      // Neither a new source nor a later watch goes back to it.
      ShareCapture.debugOpen = () async => FakeCapture('window');
      await a.act(() => a.vc.switchScreenShareSource('7', windowHwnd: 7));
      await b.run(() => b.vc.stopWatchingScreenShare('alice'));
      await room.flush();
      await b.watch('alice');
      expect(sounds, hasLength(1));
      expect(b.hears(a), {'channel'});
    });

    test('as it started, nobody is ever put on it', () async {
      ShareSound.debugOpen = (c) async {
        final s = FakeShareSound(log, c, 9)..playing = false;
        sounds.add(s);
        return s;
      };
      final a = await room.sharer('alice');
      final b = await room.member('bob');
      await b.watch('alice');
      expect(b.hears(a), {'channel'});
      expect(sounds.single.disposed, isTrue);
    });
  });

  test('a share no longer watched is not heard, whatever its leg does',
      () async {
    await room.sharer('alice');
    final b = await room.member('bob');
    await b.watch('alice');
    expect(b.pcs.single.loudest, 0.5);
    // ignore: invalid_use_of_protected_member, invalid_use_of_visible_for_testing_member
    b.vc.state = b.vc.state.copyWith(watchingScreenShares: const {});
    ShareAudioLevel.refreshLegs();
    await settleSound();
    expect(b.pcs.single.loudest, 0);
  });

  test('a Watch pressed while the old leg still closes is answered', () async {
    final a = await room.sharer('alice');
    final b = await room.member('bob');
    await b.watch('alice');
    final gate = b.pcs.single.closeGate = Completer<void>();
    await b.run(() async {
      final stopping = b.vc.stopWatchingScreenShare('alice');
      await pumpEventQueue();
      await b.vc.watchScreenShare('alice');
      gate.complete();
      await stopping;
    });
    await room.flush();
    expect(b.vc.state.watchingScreenShares, {'alice'});
    expect(a.pcs.where((pc) => !pc.closed), hasLength(1));
    expect(b.hears(a), {'track'});
  });

  test('a watch while the sound has no source gets the data channel', () async {
    final a = await room.sharer('alice');
    final b = await room.member('bob');
    await sounds.single.stop();
    await b.watch('alice');
    expect(b.hears(a), {'channel'});
  });

  group('a new source', () {
    test('keeps every leg, and each capture stops before the redirect goes',
        () async {
      final a = await room.sharer('alice', redirect: true);
      final b = await room.member('bob');
      await b.watch('alice');
      expect(
          log.indexOf('redirect arm'), lessThan(log.indexWhere((l) => l.startsWith('sound open'))));
      expect(sounds.single.capture.excludePid, _Mesh.childPid);
      log.clear();
      a.vc.debugArmEveryShare = true;
      ShareCapture.debugOpen = () async => FakeCapture('window');
      expect(await a.vc.switchScreenShareSource('7', windowHwnd: 7), isTrue);
      await room.flush();
      expect(
          log.where((l) =>
              l != 'sound stopped' &&
              (l.startsWith('sound') ||
                  l.startsWith('channel') ||
                  l.startsWith('redirect'))),
          [
            'sound stop',
            'channel stop',
            'redirect disarm',
            'sound play window 7',
            'channel start',
          ]);
      log.clear();
      expect(await a.vc.switchScreenShareSource('2'), isTrue);
      expect(log.indexOf('redirect arm'),
          lessThan(log.indexOf('sound play screen without ${_Mesh.childPid}')));
      expect(b.hears(a), {'track'});
      expect(b.pcs, hasLength(1));
      expect(sounds, hasLength(1), reason: 'one track for the whole share');
    });

    test('waits for the sound of the one before to open', () async {
      final gate = Completer<void>();
      final open = ShareSound.debugOpen!;
      var opening = 0;
      ShareSound.debugOpen = (c) async {
        opening++;
        final sound = await open(c);
        await gate.future;
        return sound;
      };
      final a = await room.member('alice', sharing: 'screen');
      a.vc
        ..debugArmEveryShare = true
        ..debugShareAudioStarter = a.startChannel
        ..debugAdoptShare(originPeer: 'alice', shareAudio: true);
      final starting = a.run(() =>
          a.vc.debugFinishShareStart(armRedirect: true, shareAudio: true));
      await until(() => opening == 1);
      ShareCapture.debugOpen = () async => FakeCapture('window');
      final moving = a.vc.switchScreenShareSource('7', windowHwnd: 7);
      await settleSound();
      expect(log, isNot(contains('redirect disarm')));
      gate.complete();
      await starting;
      expect(await moving, isTrue);
      await room.flush();
      expect(
          [for (final s in sounds) if (s.live) FakeShareSound.where(s.capture)],
          ['window 7']);
      expectVoicesKeptOut(log);
    });

    test('is not seen with the sound of the old one', () async {
      final a = await room.sharer('alice');
      final b = await room.member('bob');
      await b.watch('alice');
      log.clear();
      // The leg refuses it and is then offered again from the new source.
      (a.legs.single as _Leg).refusesSource = () => log.add('picture moves');
      ShareCapture.debugOpen = () async => FakeCapture('window');
      expect(await a.vc.switchScreenShareSource('7', windowHwnd: 7), isTrue);
      await room.flush();
      expect(log.indexOf('picture moves'), greaterThan(log.indexOf('sound stopped')));
      expect(a.pcs, hasLength(2));
      expect(b.hears(a), {'track'}, reason: 'the rebuilt leg keeps the track');
    });

    test('the helper refuses moves its viewers to the data channel', () async {
      final a = await room.sharer('alice');
      final b = await room.member('bob');
      await b.watch('alice');
      sounds.single.refuses = true;
      ShareCapture.debugOpen = () async => FakeCapture('window');
      await a.act(() => a.vc.switchScreenShareSource('7', windowHwnd: 7));
      await room.flush();
      expect(b.hears(a), {'channel'});
    });
  });

  for (final (how, end) in [
    ('stopped', (VoiceChannelNotifier vc) => vc.stopScreenShare()),
    ('left behind', (VoiceChannelNotifier vc) => vc.leaveChannel()),
  ]) {
    test('a share $how goes silent first, and its track goes after its legs',
        () async {
      final a = await room.sharer('alice', redirect: true);
      final b = await room.member('bob');
      await b.watch('alice');
      log.clear();
      await end(a.vc);
      final order = [
        for (final step in [
          'sound stop',
          'alice0 close',
          'sound dispose',
          'redirect disarm'
        ])
          log.indexOf(step),
      ];
      expect(order, isNot(contains(-1)));
      expect(order.first, 0);
      expect(log.indexOf('sound dispose'),
          greaterThan(log.indexOf('alice0 close')));
      expect(log.indexOf('redirect disarm'),
          greaterThan(log.indexOf('sound stop')));
    });
  }

  test('a forwarder never gets the sound, its viewers hear the data channel',
      () async {
    final a = await room.sharer('alice');
    final b = await room.member('bob')..route = 'relay';
    await b.watch('alice', settle: false);
    expect(room.sent.map((m) => m.type), contains('screen_assign'));
    expect(a.pcs, hasLength(1));
    expect([for (final t in a.pcs.single.all) t.kind], ['video']);
    expect(a.vc.shareAudioTargets, {'bob'});
  });

  /// Bob, a friend, watches directly and carries the share for others; carol
  /// asks for it from behind a relayed connection.
  group('a viewer whose picture changes its supplier', () {
    Future<(_Member, _Member, _Member)> three({bool oldCarol = false}) async {
      final a = await room.sharer('alice');
      final b = await room.member('bob')
        ..route = 'direct'
        ..carries = true;
      final c = await room.member('carol')
        ..route = 'relay'
        ..old = oldCarol;
      room.step = () {
        for (final m in [b, c]) {
          expect(m.hears(a).length, lessThan(2), reason: '${m.id} hears it twice');
        }
      };
      await b.watch('alice');
      expect(b.hears(a), {'track'});
      return (a, b, c);
    }

    /// The forwarder [m] runs lets go of alice's share.
    Future<void> dropsShare(_Member a, _Member m) async {
      await a.run(() => a.vc.handleForwarderSignal(
          m.id,
          'fwd_error',
          jsonEncode({
            'origin': {'peer': 'alice'},
            'code': 'shutting_down',
          })));
      await room.flush();
    }

    for (final oldCarol in [false, true]) {
      test(
          'moves to the data channel and back${oldCarol ? ', a 0.15.2 one '
              'staying there' : ''}', () async {
        final (a, b, c) = await three(oldCarol: oldCarol);
        await c.watch('alice');
        expect(room.attached, unorderedEquals(['bob>bob', 'carol>bob']));
        expect([b.hears(a), c.hears(a)], [{'channel'}, {'channel'}]);
        expect(a.vc.debugDirectLeg('bob'), isNull);

        await dropsShare(a, b);
        final way = oldCarol ? 'channel' : 'track';
        expect([b.hears(a), c.hears(a)], [{'track'}, {way}]);
        expect(a.vc.shareAudioTargets, {if (oldCarol) 'carol'});
        expect(a.sealed('screen:bob'), {'screen_video', 'screen_audio'});
      });
    }

    test('keeps the track when the forwarder never got built', () async {
      final (a, b, c) = await three();
      a.ingestFails = true;
      await c.watch('alice');
      expect([b.hears(a), c.hears(a)], [{'track'}, {'track'}]);
      expect(b.pcs, hasLength(1), reason: 'its leg was not touched');
    });

    test('comes back to the data channel once the capture helper quit',
        () async {
      final (a, b, c) = await three();
      await c.watch('alice');
      await a.act(sounds.single.quit);
      await room.flush();
      expect([b.hears(a), c.hears(a)], [{'channel'}, {'channel'}]);
      await dropsShare(a, b);
      expect([b.hears(a), c.hears(a)], [{'channel'}, {'channel'}]);
      expect(b.pcs.last.playing, isEmpty);
    });
  });

  test('a watched share\'s sound joins our entire-screen redirect', () async {
    final a = await room.sharer('alice');
    final b = await room.sharer('bob', redirect: true, watches: 'alice');
    final moved = <double>[];
    b.vc.debugRedirectSound =
        (heard) async => moved.addAll([for (final h in heard) h.volume]);
    await b.watch('alice');
    expect(moved, isNotEmpty, reason: 'a sound that came later');
    moved.clear();
    await b.vc.debugArmVoiceRedirect();
    expect(moved, [0.5], reason: 'a sound already playing as it arms');
    expect(b.hears(a), {'track'});
  });

  test('a sound whose decryptor could not be made comes over the data channel',
      () async {
    final grace = RemoteAudioGuard.unopenedGrace;
    final settle = VoiceChannelNotifier.oldPeerDropSettle;
    RemoteAudioGuard.unopenedGrace = const Duration(seconds: 1);
    VoiceChannelNotifier.oldPeerDropSettle = Duration.zero;
    addTearDown(() {
      RemoteAudioGuard.unopenedGrace = grace;
      VoiceChannelNotifier.oldPeerDropSettle = settle;
    });
    final a = await room.sharer('alice');
    final b = await room.member('bob');
    b.factory.failReceivers = true;
    await b.watch('alice');
    expect(b.pcs.first.loudest, 0);
    b.factory.failReceivers = false;
    // A busy machine gives up on the leg late, so the wait is for the new one.
    for (var i = 0; i < 50 && b.pcs.length < 2; i++) {
      await b.act(
          () => Future<void>.delayed(const Duration(milliseconds: 100)));
      await room.flush();
    }
    expect(b.pcs.length, greaterThan(1));
    expect(b.hears(a), {'channel'});
  });

  test('a sound that keeps failing to open comes over the data channel, '
      'whatever the picture says and however often it was watched again',
      () async {
    final grace = VoiceChannelNotifier.shareDecryptGrace;
    final settle = VoiceChannelNotifier.oldPeerDropSettle;
    VoiceChannelNotifier.shareDecryptGrace = const Duration(milliseconds: 20);
    VoiceChannelNotifier.oldPeerDropSettle = Duration.zero;
    addTearDown(() {
      VoiceChannelNotifier.shareDecryptGrace = grace;
      VoiceChannelNotifier.oldPeerDropSettle = settle;
    });
    final a = await room.sharer('alice');
    final b = await room.member('bob');
    await b.watch('alice');
    for (var i = 0; i < 3; i++) {
      await b.act(() => b.legs.last.onBlind!('black'));
      await room.flush();
    }
    await b.act(() => b.vc
      ..debugCryptorState('alice', kShareSoundKind, true,
          FrameCryptorState.FrameCryptorStateDecryptionFailed)
      ..debugCryptorState('alice', 'screen_video', true,
          FrameCryptorState.FrameCryptorStateOk));
    await room.flush();
    expect(b.pcs, hasLength(5));
    expect(b.hears(a), {'channel'});
    final watch = room.sent.lastWhere((m) => m.type == 'screen_watch');
    expect((jsonDecode(watch.payload) as Map)['audio_track'], isFalse);
    // A sharer that offers it all the same.
    await b.act(() => b.vc.stopWatchingScreenShare('alice'));
    await room.flush();
    b.route = 'direct';
    await b.watch('alice');
    expect(sections(room.sdps('screen_offer').last), contains('audio sendonly'));
    expect(b.hears(a), {'channel'});
    b.route = '';
    await b.act(() => b.vc.stopWatchingScreenShare('alice'));
    await room.flush();
    await b.run(() => b.vc.handleSignal('alice', 'screen_state',
        jsonEncode({'enabled': false}), 'srv', 'vc'));
    await b.run(() => b.vc.handleSignal('alice', 'screen_state',
        jsonEncode({'enabled': true}), 'srv', 'vc'));
    await b.watch('alice');
    expect(b.hears(a), {'track'}, reason: 'another share, another try');
  });

  group('a share whose connection fails', () {
    setUp(() {
      final settle = VoiceChannelNotifier.oldPeerDropSettle;
      VoiceChannelNotifier.oldPeerDropSettle = const Duration(milliseconds: 5);
      addTearDown(() => VoiceChannelNotifier.oldPeerDropSettle = settle);
    });

    testWidgets('is asked for afresh, three times, and then given up',
        (tester) async {
      await showApp(tester);
      late _Member a, b;
      await tester.runAsync(() async {
        a = await room.sharer('alice');
        b = await room.member('bob');
        await b.watch('alice');
        for (var legs = 2; legs <= 4; legs++) {
          await b.fail();
          expect(b.pcs, hasLength(legs));
          expect(b.pcs.where((pc) => !pc.closed), hasLength(1));
          expect(b.vc.state.watchingScreenShares, {'alice'});
          expect(b.hears(a), {'track'});
        }
      });
      expect(await toldOfFailedShare(tester), isFalse);
      await tester.runAsync(b.fail);
      expect(b.vc.state.watchingScreenShares, isEmpty);
      expect(b.pcs, hasLength(4));
      expect(b.pcs.every((pc) => pc.closed), isTrue);
      expect(a.pcs.every((pc) => pc.closed), isTrue,
          reason: 'the sharer encodes for nobody');
      expect(await toldOfFailedShare(tester), isTrue);
    });

    test('is left alone while it may still connect', () async {
      final a = await room.sharer('alice');
      final b = await room.member('bob');
      await b.watch('alice');
      final leg = b.legs.single
        ..setupFailureGrace = const Duration(seconds: 2);
      await b.act(() => leg
        ..debugConnectionState(
            RTCPeerConnectionState.RTCPeerConnectionStateConnecting)
        ..debugConnectionState(
            RTCPeerConnectionState.RTCPeerConnectionStateFailed));
      await b.act(() => leg.debugConnectionState(
          RTCPeerConnectionState.RTCPeerConnectionStateConnected));
      await room.flush();
      expect(b.pcs, hasLength(1));
      expect(b.hears(a), {'track'});
    });

    test('keeps its picture while it is only suspected dead', () async {
      await room.sharer('alice');
      final b = await room.member('bob');
      await b.watch('alice');
      for (var i = 0; i < 4; i++) {
        await b.act(() => b.legs.single.onDisconnected!());
        await room.flush();
      }
      expect(b.pcs.single.closed, isFalse);
      expect(b.vc.state.watchingScreenShares, {'alice'});
    });

    for (final (what, after) in <(String, VoiceChannelState Function(VoiceChannelState))>[
      ('the share ended', (s) => s.copyWith(peerScreenSharing: const {})),
      ('we left the room', (s) => const VoiceChannelState()),
    ]) {
      testWidgets('says nothing once $what', (tester) async {
        await showApp(tester);
        await tester.runAsync(() async {
          await room.sharer('alice');
          final b = await room.member('bob');
          await b.watch('alice');
          for (var i = 0; i < 3; i++) {
            await b.fail();
          }
          // The state moves before the leg is closed.
          // ignore: invalid_use_of_protected_member, invalid_use_of_visible_for_testing_member
          b.vc.state = after(b.vc.state);
          room.sent.clear();
          await b.fail();
          expect(room.sent, isEmpty);
        });
        expect(await toldOfFailedShare(tester), isFalse);
      });
    }

    test('starts afresh too once no forwarder is left to try', () async {
      final a = await room.sharer('alice');
      final b = await room.member('bob')
        ..route = 'direct';
      final c = await room.member('carol')
        ..route = 'relay';
      await b.watch('alice');
      await c.watch('alice');
      expect(room.attached, isNotEmpty);
      final before = c.pcs.length;
      // Both requests for another way are lost.
      room.hold = true;
      for (var i = 0; i < 2; i++) {
        await c.act(() => c.legs.last.onDisconnected!());
      }
      room.hold = false;
      await c.fail();
      expect(c.pcs.length, greaterThan(before));
      expect(c.hears(a), isNotEmpty);
    });

    testWidgets('is never given up on a suspicion, behind a forwarder either',
        (tester) async {
      await showApp(tester);
      late _Member c;
      await tester.runAsync(() async {
        await room.sharer('alice');
        final b = await room.member('bob')
          ..route = 'direct';
        c = await room.member('carol')
          ..route = 'relay';
        // Her own asks name the same way.
        room.rewrite = (m) =>
            m.from == 'carol' && m.payload.contains('"want":true')
                ? jsonEncode(
                    {...(jsonDecode(m.payload) as Map), 'route': 'relay'})
                : m.payload;
        await b.watch('alice');
        await c.watch('alice');
        // Two requests for another way are lost, then a fresh watch, until
        // every try is spent and once more.
        for (var i = 0; i < 12; i++) {
          room.hold = i % 3 != 2;
          await c.act(() => c.legs.last.onDisconnected!());
          room.hold = false;
          await room.flush();
        }
        expect(c.legs, hasLength(4), reason: 'three fresh watches');
        expect(c.legs.last.failed, isFalse);
      });
      expect(c.vc.state.watchingScreenShares, {'alice'});
      expect(await toldOfFailedShare(tester), isFalse);
      await tester.runAsync(c.fail);
      expect(c.vc.state.watchingScreenShares, isEmpty);
      expect(await toldOfFailedShare(tester), isTrue);
    });
  });

  /// The server on screen lists an open room of the same id, which decides
  /// nothing (R-ME-23).
  group('in a restricted room', () {
    const server = 1, own = 2, own2 = 3;
    setUp(() => _Api.restricted = true);

    Future<void> key(int epoch, int k, {required bool ofRoom}) async {
      for (final m in room.members.values) {
        await m.act(() => m.vc.onEpochChanged(
            'srv', epoch, Uint8List(32)..fillRange(0, 32, k),
            channelId: ofRoom ? 'vc' : null));
      }
      await room.flush();
    }

    test('the sound is sealed with the room\'s own key, never the server\'s',
        () async {
      final a = await room.sharer('alice', keyed: false);
      final b = await room.member('bob', keyed: false);
      await key(5, server, ofRoom: false);
      await b.watch('alice');
      expect(sections(room.sdps('screen_offer').single), ['video sendonly']);
      expect(b.hears(a), {'channel'});

      await key(6, own, ofRoom: true);
      expect(b.hears(a), {'channel'}, reason: 'the leg stays as answered');
      await b.run(() => b.vc.stopWatchingScreenShare('alice'));
      await room.flush();
      await b.watch('alice');
      expect(b.hears(a), {'track'});
      expect(a.soundKey, own);
      expect(b.soundKey, own);

      await key(9, server, ofRoom: false);
      expect([a.soundKey, b.soundKey], [own, own]);
      for (final m in [a, b]) {
        expect(m.factory.keys.slots.values.map((k) => k.first), [own]);
      }
    });

    test('a key change moves the sound of a running leg', () async {
      final a = await room.sharer('alice', keyed: false);
      final b = await room.member('bob', keyed: false);
      await key(6, own, ofRoom: true);
      await b.watch('alice');
      expect([a.soundKey, b.soundKey], [own, own]);
      await key(7, own2, ofRoom: true);
      expect([a.soundKey, b.soundKey], [own2, own2]);
      expect(b.hears(a), {'track'});
      expect(b.pcs, hasLength(1));
    });
  });

  group('a leg that lands after its room was left', () {
    test('sends no sound', () async {
      final a = await room.sharer('alice');
      final b = await room.member('bob');
      final gate = a.pcGate = Completer<void>();
      final watching = b.watch('alice');
      await until(() => a.pcs.isNotEmpty);
      await a.leave();
      gate.complete();
      await watching;
      expect(room.sdps('screen_offer'), isEmpty);
      expect(a.pcs.single.closed, isTrue);
      expect(sounds.single.disposed, isTrue);
    });

    test('plays none, whichever room we sit in by then', () async {
      for (final step in ['before the leg', 'while it is made']) {
        final a = await room.sharer('alice');
        final b = await room.member('bob');
        final gate = Completer<void>();
        step == 'before the leg' ? b.outputGate = gate : b.pcGate = gate;
        final watching = b.watch('alice').catchError((_) {});
        await until(() => step == 'before the leg'
            ? b.waitsForOutput
            : b.pcs.isNotEmpty);
        await b.leave();
        b.vc.debugAdoptCall(await b.mesh(keyed: true));
        gate.complete();
        await watching;
        ShareAudioLevel.refreshLegs();
        await settleSound();
        expect(b.hears(a), isEmpty, reason: step);
        room.members.clear();
      }
    });

    test('keeps no sound a start opened meanwhile', () async {
      final gate = Completer<void>();
      final open = ShareSound.debugOpen!;
      var opening = false;
      ShareSound.debugOpen = (c) async {
        opening = true;
        await gate.future;
        return open(c);
      };
      final a = await room.member('alice', sharing: 'screen');
      a.vc.debugAdoptShare(originPeer: 'alice', shareAudio: true);
      final starting = a.run(() =>
          a.vc.debugFinishShareStart(armRedirect: false, shareAudio: true));
      await until(() => opening);
      await a.leave();
      gate.complete();
      await starting;
      expect(sounds.single.disposed, isTrue);
      expect(log, isNot(contains('channel start')));
    });
  });
}

/// Each media section with its direction.
List<String> sections(String sdp) => [
      for (final part in sdp.split('m=').skip(1))
        '${part.split(' ').first} '
            '${RegExp(r'a=(sendrecv|sendonly|recvonly|inactive)').firstMatch(part)![1]}',
    ];

/// Fails when [step] is never reached.
Future<void> until(bool Function() step) async {
  for (var i = 0; i < 200 && !step(); i++) {
    await Future<void>.delayed(const Duration(milliseconds: 5));
  }
  expect(step(), isTrue, reason: 'never got there');
}

typedef _Msg = ({String from, String to, String type, String payload});

/// The room's members and the node between them.
class _Room {
  _Room(this.log);
  final List<String> log;
  final members = <String, _Member>{};
  final sent = <_Msg>[];
  final _queue = <_Msg>[];

  /// What a changed peer or an older node makes of a message.
  String Function(_Msg m)? rewrite;

  /// Nothing is delivered.
  bool hold = false;

  /// Runs after each message.
  void Function()? step;

  /// `viewer>forwarder` of each leg a forwarder was asked for.
  final attached = <String>[];

  /// A forwarder's part: it offers the picture to whoever attaches.
  Future<void> forward(String forwarder, String type, String payload) async {
    if (type != 'fwd_attach') return;
    final viewer = speaking!;
    attached.add('$viewer>$forwarder');
    final pc = SharePc('$forwarder-to-$viewer', log);
    await pc.addTransceiver(
        track: FakeJsepTrack('v', kind: 'video'),
        init: RTCRtpTransceiverInit(direction: TransceiverDirection.SendOnly));
    final sdp = (await pc.createOffer(const {'mandatory': {}})).sdp!;
    _queue.add((
      from: forwarder,
      to: viewer,
      type: 'fwd_egress_offer',
      payload: jsonEncode({
        'origin': (jsonDecode(payload) as Map)['origin'],
        'sdp': markShareSframe(sdp),
      }),
    ));
  }
  /// Whose app runs now. The zone tells, since a timer of one member fires
  /// while another one's message is handled; [_turn] is for code outside any.
  String? get speaking => Zone.current[#speaking] as String? ?? _turn;
  String? _turn;

  List<String> sdps(String type) => [
        for (final m in sent)
          if (m.type == type) (jsonDecode(m.payload) as Map)['sdp'] as String,
      ];

  void post(String to, String type, String payload) {
    final m = (from: speaking!, to: to, type: type, payload: payload);
    sent.add(m);
    if (!hold) _queue.add(m);
  }

  Future<void> flush() async {
    for (var quiet = 0; quiet < 3;) {
      await pumpEventQueue();
      await Future<void>.delayed(const Duration(milliseconds: 3));
      if (_queue.isEmpty) {
        quiet++;
        continue;
      }
      quiet = 0;
      final m = _queue.removeAt(0);
      final to = members[m.to];
      if (to == null) continue;
      final payload = rewrite?.call(m) ?? m.payload;
      await to.run(() => m.type.startsWith('fwd_')
          ? to.vc.handleForwarderSignal(m.from, m.type, payload)
          : to.vc.handleSignal(m.from, m.type, payload, 'srv', 'vc'));
      step?.call();
    }
    await settleSound();
  }

  Future<_Member> member(String id, {bool keyed = true, String? sharing}) async {
    final m = _Member(id, this,
        VoiceChannelState(
          currentServerId: 'srv',
          currentChannelId: 'vc',
          currentChannelName: 'room',
          isScreenSharing: sharing != null,
          peerScreenSharing: {if (id != 'alice') 'alice': true},
        ));
    members[id] = m;
    m.vc.debugAdoptCall(await m.mesh(keyed: keyed),
        audioConnected: {'alice', 'bob', 'carol'}..remove(id),
        captureStream: sharing == null ? null : FakeCapture(sharing));
    addTearDown(() async {
      await m.vc.stopScreenShare();
      // A watch keeps timers that would ask a room that is gone.
      await m.run(() async {
        for (final sharer in m.vc.state.watchingScreenShares) {
          await m.vc.stopWatchingScreenShare(sharer);
        }
      });
      m.container.dispose();
    });
    return m;
  }

  Future<_Member> sharer(String id,
      {bool keyed = true, bool redirect = false, String? watches}) async {
    final m = await member(id, keyed: keyed, sharing: 'screen-$id');
    m.vc
      ..debugShareAudioStarter = m.startChannel
      ..debugAdoptShare(originPeer: id, shareAudio: true);
    await m.run(() =>
        m.vc.debugFinishShareStart(armRedirect: redirect, shareAudio: true));
    m.vc.debugAdoptShare(originPeer: id, shareAudio: true);
    return m;
  }
}

class _Member {
  _Member(this.id, this.room, VoiceChannelState state) {
    container = ProviderContainer(overrides: [
      voiceChannelProvider.overrideWith(() => _Seat(state)),
      webRtcProvider.overrideWith(() => _Dc(dc)),
      forwarderInfoProvider.overrideWith(_Vps.new),
      audioOutputDeviceProvider.overrideWith(() => _NoOutput(this)),
      channelListProvider.overrideWith(_OnScreen.new),
    ]);
    vc = container.read(voiceChannelProvider.notifier)
      ..debugDirectLegFactory = _leg
      ..debugIncomingLegFactory = _leg
      ..debugIngestLegFactory =
          () => ingestFails ? _FailingLeg(id) : _leg();
  }
  final String id;
  final _Room room;
  late final ProviderContainer container;
  late final VoiceChannelNotifier vc;
  late final dc = _FakeWebRtc(this);
  late final factory = FakeFrameCryptorFactory(calls: room.log);
  final pcs = <SharePc>[];
  final legs = <ScreenShareService>[];
  FrameCryptorService? cryptors;

  /// Runs 0.15.2: its watch says nothing of the track.
  bool old = false;
  String route = '';

  /// Its watch offers to carry the share for others.
  bool carries = false;

  /// Native cannot make its legs to a forwarder.
  bool ingestFails = false;

  /// Its connections, or the step before one, wait for these.
  Completer<void>? pcGate, outputGate;
  bool waitsForOutput = false;

  Future<void> leave() => run(() async {
        await vc.leaveChannel();
        vc.onLocalLeft();
      });

  /// The key its cryptor of a share's sound runs on, by its first byte.
  int? get soundKey {
    final c = factory.made.lastWhere((c) =>
        !c.disposed && (c.sender?.track ?? c.receiver?.track)?.kind == 'audio');
    return factory.keys.slots[c.slot]?.first;
  }

  ScreenShareService _leg() {
    final pc = SharePc('$id${pcs.length}', room.log);
    pcs.add(pc);
    final leg = _Leg(id);
    legs.add(leg);
    return leg
      ..debugPeerConnectionFactory = ((_) async {
        await pcGate?.future;
        return pc;
      })
      ..debugRendererFactory = _Renderer.new;
  }

  Future<VoiceChannelService> mesh({required bool keyed}) async {
    final fc = cryptors = FrameCryptorService(factory: factory);
    await fc.init();
    if (keyed) await fc.rotateKey(1, Uint8List(32));
    return _Mesh(id, room.log)..frameCryptor = fc;
  }

  Set<String> sealed(String name) => cryptors!.sealedKinds(name);

  /// Signals sent meanwhile are this member's.
  Future<T> run<T>(Future<T> Function() step) async {
    final before = room._turn;
    room._turn = id;
    try {
      return await runZoned(step, zoneValues: {#speaking: id});
    } finally {
      room._turn = before ?? id;
    }
  }

  /// [step], and what it sets off without waiting for it.
  Future<void> act(FutureOr<Object?> Function() step) => run(() async {
        await step();
        await Future<void>.delayed(const Duration(milliseconds: 60));
        await settleSound();
      });

  Future<void> watch(String sharer, {bool settle = true}) async {
    final asks = <String, dynamic>{'want': true, 'route': route};
    if (old || route.isNotEmpty) {
      // Its app watches; only what its watch says differs.
      room.hold = true;
      await run(() => vc.watchScreenShare(sharer));
      await pumpEventQueue();
      room.hold = false;
      await room.members[sharer]!.run(() => room.members[sharer]!.vc
          .handleSignal(id, 'screen_watch',
              jsonEncode({
            ...asks,
            'fwd_capable': carries,
            if (!old) 'audio_track': true,
          }), 'srv', 'vc'));
    } else {
      await run(() => vc.watchScreenShare(sharer));
      await pumpEventQueue();
      final m = room._queue.removeAt(
          room._queue.indexWhere((m) => m.type == 'screen_watch'));
      final far = room.members[sharer]!;
      await far.run(
          () => far.vc.handleSignal(id, m.type, m.payload, 'srv', 'vc'));
    }
    if (settle) await room.flush();
  }

  /// Its newest leg finds no route to the other end.
  Future<void> fail() async {
    await act(() => legs.last
      ..setupFailureGrace = Duration.zero
      ..debugConnectionState(
          RTCPeerConnectionState.RTCPeerConnectionStateFailed));
    await room.flush();
  }

  /// The ways [sharer]'s sound reaches this member's speakers now.
  Set<String> hears(_Member sharer) {
    dc.got.clear();
    if (sharer.channel?.stopped == false) sharer.channel!.emit();
    final live = pcs.any((pc) => !pc.closed && pc.loudest > 0);
    return {
      if (live) 'track',
      if (dc.got.contains(sharer.id) && vc.acceptsShareAudioFrom(sharer.id))
        'channel',
    };
  }

  _Channel? channel;
  Future<ShareAudioCapture?> startChannel(
      void Function(Uint8List) onPacket) async {
    room.log.add('channel start');
    return channel = _Channel(room.log, onPacket);
  }
}

class _Leg extends ScreenShareService {
  _Leg(String id) : super(localPeerId: id, iceServers: const {});

  /// Set: it cannot take another source, and says so here.
  void Function()? refusesSource;
  @override
  Future<bool> replaceCaptureStream(MediaStream stream) async {
    if (refusesSource == null) return super.replaceCaptureStream(stream);
    refusesSource!();
    return false;
  }

  @override
  Future<String?> gatheredLocalSdp(
          {Duration timeout = const Duration(seconds: 10)}) async =>
      'v=0';
}

class _FailingLeg extends _Leg {
  _FailingLeg(super.id);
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
      throw StateError('native: no leg');
}

class _Channel implements ShareAudioCapture {
  _Channel(this.log, this.onPacket);
  final List<String> log;
  final void Function(Uint8List) onPacket;
  bool stopped = false;
  void emit() => onPacket(Uint8List(4));
  @override
  bool get isActive => !stopped;
  @override
  Future<void> stop() async {
    stopped = true;
    log.add('channel stop');
  }
}

class _Seat extends VoiceChannelNotifier {
  _Seat(this.start);
  final VoiceChannelState start;
  @override
  VoiceChannelState build() => start;
}

class _Mesh extends VoiceChannelService {
  _Mesh(String id, this.log) : super(localPeerId: id, iceServers: const {});
  static const childPid = 77;
  final List<String> log;
  @override
  Future<int> startVoiceRedirect() async {
    log.add('redirect arm');
    return childPid;
  }

  @override
  Future<void> stopVoiceRedirect() async => log.add('redirect disarm');
  @override
  Future<void> closeAll() async {}
}

class _Dc extends WebRtcNotifier {
  _Dc(this.service_);
  final WebRtcService service_;
  @override
  WebRtcService get service => service_;
}

class _FakeWebRtc extends WebRtcService {
  _FakeWebRtc(this.me) : super(localPeerId: me.id, iceServers: const {});
  final _Member me;

  /// Who sent us share audio.
  final got = <String>[];
  @override
  void sendScreenAudio(String peerId, Uint8List payload) =>
      me.room.members[peerId]?.dc.got.add(me.id);
}

class _NoOutput extends AudioOutputDeviceNotifier {
  _NoOutput(this.me);
  final _Member me;
  @override
  Future<String?> build() async {
    me.waitsForOutput = true;
    await me.outputGate?.future;
    return null;
  }
}

class _OnScreen extends ChannelListNotifier {
  @override
  Map<String, ChannelInfo> build() =>
      const {'vc': ChannelInfo(channelId: 'vc', name: 'open')};
}

class _Vps extends ForwarderInfoNotifier {
  @override
  ForwarderInfo build() => const ForwarderInfo(peerId: 'fwd-vps', online: true);
}

class _Renderer extends RTCVideoRenderer {
  @override
  Future<void> initialize() async {}
  @override
  set srcObject(MediaStream? stream) {}
  @override
  // ignore: must_call_super
  Future<void> dispose() async {}
}

class _Api implements RustLibApi {
  static late _Room room;
  static bool restricted = false;

  @override
  Future<List<crdt_api.ChannelFfi>> crateApiCrdtGetServerChannels(
          {required String serverId}) async =>
      [
        crdt_api.ChannelFfi(
          channelId: 'vc',
          name: 'vc',
          channelType: 'voice',
          visibility: restricted ? 'moderator' : 'everyone',
          posting: 'everyone',
          slowMode: 0,
          mediaOnly: false,
          visibilityLabels: const [],
          postingLabels: const [],
          meCanSee: true,
          meCanPost: true,
          chatOpen: true,
          voiceChat: 'server',
          nsfw: false,
          nsfwHidden: false,
        ),
      ];

  @override
  bool crateApiNetworkPeerLegRelayOnly(
          {required String localMaster, required String peerId}) =>
      false;
  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => room.speaking;
  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) async =>
      room.post(peerId, signalType, payload);
  @override
  Future<void> crateApiNetworkForwarderSendSignal({
    required String forwarderPeerId,
    required String signalType,
    required String payload,
  }) =>
      room.forward(forwarderPeerId, signalType, payload);
  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
