/// A DM call's share whose sound is a track (R-ME-02, R-ME-19), both ends with
/// their real services: the peer hears it once, on the leg or over the data
/// channel, and no capture of ours outlives its leg or the voice redirect.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/core/services/remote_audio_guard.dart';
import 'package:hollow/src/core/services/screen_audio_capturer.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/share_sframe.dart';
import 'package:hollow/src/core/services/share_sound.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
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
  late _Call wire;
  late _Side a, b;
  setUp(() {
    ShareCapture.debugRenderer = _Renderer.new;
    ShareCapture.debugOpen = () async => FakeCapture('screen');
    wire = _Api.wire = _Call(log);
    a = wire.side('alice', 'bob');
    b = wire.side('bob', 'alice');
  });
  tearDown(() async {
    await a.act(a.call.stopScreenShare);
    // A watch keeps a timer that would ask a call that is gone.
    await a.call.stopWatchingRemoteScreenShare();
    await b.call.stopWatchingRemoteScreenShare();
    a.container.dispose();
    b.container.dispose();
    ShareCapture.debugOpen = null;
    ShareCapture.debugRenderer = null;
    ShareCapture.ownShares.debugReset();
  });

  test('between two such apps it plays on the leg, sealed, and only there',
      () async {
    await a.share();
    await b.watch();
    expect(b.hears(a), {'track'});
    expect(shareSdpSeals(wire.offers.single), {'screen_video', 'screen_audio'});
    expect(log, isNot(contains('channel start')));
    expect(b.call.acceptsShareAudioFrom('alice'), isFalse,
        reason: 'it would play twice');
    await b.unwatch();
    expect(b.hears(a), isEmpty);
    expect(sounds.single.disposed, isTrue, reason: 'one per leg');
    await b.watch();
    expect(b.hears(a), {'track'});
    expect(sounds, hasLength(2));
  });

  test('a peer without the track hears the data channel', () async {
    b.old = true;
    await a.share();
    await b.watch();
    expect(b.hears(a), {'channel'});
    expect(sounds, isEmpty);
    expect(shareSdpSeals(wire.offers.single), {'screen_video'});
  });

  test('a sharer without the track is heard over the data channel', () async {
    wire.rewrite = (m) => m.type != 'screen_watch'
        ? m.payload
        : (Map.of(jsonDecode(m.payload) as Map)..remove('audio_track'))
            .toJson();
    await a.share();
    await b.watch();
    expect(b.hears(a), {'channel'});
  });

  group('no sound leaves or enters unsealed', () {
    test('a call without a key carries none on its leg', () async {
      a.key('');
      await a.share();
      await b.watch();
      expect(sounds, isEmpty);
      expect(b.hears(a), {'channel'});
    });

    test('a viewer takes none whose sharer does not say it is sealed',
        () async {
      wire.rewrite = (m) =>
          m.payload.replaceFirst('screen_video,screen_audio', 'screen_video');
      await a.share();
      await b.watch();
      expect(b.pcs.single.playing, isEmpty);
      expect(b.hears(a), {'channel'}, reason: 'its answer says so');
      expect(sounds.single.live, isFalse, reason: 'no capture for nobody');
    });

    test('a leg whose sound cannot be sealed is not offered', () async {
      a.factory.failSender = (s) => s.track?.kind == 'audio';
      await a.share();
      await b.watch();
      expect(wire.offers, isEmpty);
      expect(a.pcs.single.closed, isTrue);
      expect(sounds.single.disposed, isTrue);
    });

    test('nor one whose sound nobody sealed', () async {
      SharePc.hideSoundSender = true;
      await a.share();
      await b.watch();
      expect(wire.offers, isEmpty);
      expect(sounds.single.disposed, isTrue);
    });
  });

  test('a capture helper that quits moves the peer to the data channel',
      () async {
    await a.share();
    await b.watch();
    await a.act(sounds.single.quit);
    await wire.flush();
    expect(b.hears(a), {'channel'});
    await b.unwatch();
    await b.watch();
    expect(sounds, hasLength(1), reason: 'given up for this share');
    await a.act(a.call.stopScreenShare);
    await a.share();
    await wire.flush();
    await b.watch();
    expect(b.hears(a), {'track'}, reason: 'a new share tries again');
  });

  test('a track the viewer refused, still stopping, leaves its next leg the '
      'data channel', () async {
    await a.share();
    await b.watch(settle: false);
    wire.rewrite = (m) => m.type == 'screen_answer'
        ? m.payload.replaceAll('a=recvonly', 'a=inactive')
        : m.payload;
    final stopping = Completer<void>();
    final open = ShareSound.debugOpen!;
    ShareSound.debugOpen = (c) async =>
        (await open(c) as FakeShareSound)..stopGate = stopping;
    await wire.flush();
    expect(log, contains('sound stop'));
    expect(log, isNot(contains('sound stopped')));
    wire.rewrite = null;
    final unwatched = a.call.handleCallSignal(
        'bob', 'screen_watch', jsonEncode({'call_id': 'c1', 'want': false}));
    await a.call.handleCallSignal(
        'bob',
        'screen_watch',
        jsonEncode({'call_id': 'c1', 'want': true, 'audio_track': false}));
    await wire.flush();
    expect(b.hears(a), {'channel'});
    stopping.complete();
    await unwatched;
    await wire.flush();
    expect(b.hears(a), {'channel'}, reason: 'the refused leg is long gone');
  });

  // Over the relay these are the only way to the sharer: a peer that holds none
  // of them watches a black picture.
  group('the peer holds every candidate of the leg it was offered', () {
    setUp(() => SharePc.gathers = 3);
    const sent = ['alice0-0', 'alice0-1', 'alice0-2'];

    test('0.15.2 too, which drops one that comes before the offer', () async {
      await a.share();
      await b.watch();
      expect(b.pcs.single.taken, sent);
      expect(a.pcs.single.taken, ['bob0-0', 'bob0-1', 'bob0-2']);
      final types = [for (final m in wire.sent) if (m.from == 'alice') m.type];
      expect(types.indexOf('screen_ice'),
          greaterThan(types.indexOf('screen_offer')));
    });

    test('from 0.15.2, which sends them before the offer', () async {
      wire.offerLast = true;
      await a.share();
      await b.watch();
      expect(b.pcs.single.taken, sent);
    });

    test('only of that leg when the share is offered again', () async {
      wire.offerLast = true;
      await a.share();
      await b.watch();
      wire.offerLast = false;
      await a.act(sounds.single.quit);
      await wire.flush();
      expect(b.pcs, hasLength(2));
      expect(b.pcs.last.taken, ['alice1-0', 'alice1-1', 'alice1-2']);
    });

    test('and none of a leg that never came', () async {
      wire.drop = {'screen_offer'};
      wire.offerLast = true;
      await a.share();
      await b.watch();
      await b.unwatch();
      wire.drop = {};
      await b.watch();
      expect(b.pcs.single.taken, ['alice1-0', 'alice1-1', 'alice1-2']);
    });

    test('but not without end before an offer', () async {
      SharePc.gathers = 500;
      wire.offerLast = true;
      await a.share();
      await b.watch();
      expect(b.pcs.single.taken, hasLength(64));
    });

    test('nor when it watches nothing', () async {
      await a.share();
      final ice = jsonEncode({
        'call_id': 'c1',
        'candidate': 'stray',
        'sdpMid': '0',
        'sdpMLineIndex': 0,
        'role': 'offerer',
      });
      await b.act(() => b.call.handleCallSignal('alice', 'screen_ice', ice));
      await b.watch();
      expect(b.pcs.single.taken, sent);
    });
  });

  group('of an entire screen', () {
    setUp(() => a.window = b.window = 0);
    List<String> steps() => [
          for (final l in log)
            if (l != 'sound stopped' &&
                (l.startsWith('sound') ||
                    l.startsWith('redirect') ||
                    l.startsWith('channel') ||
                    l == 'alice0 close'))
              l,
        ];
    tearDown(() => expectVoicesKeptOut(log));

    test('the redirect is there before the capture and goes after it',
        () async {
      await a.share();
      await b.watch();
      expect(steps(), ['redirect arm', 'sound open screen without 77']);
      log.clear();
      await b.unwatch();
      expect(steps(),
          ['sound stop', 'alice0 close', 'sound dispose', 'redirect disarm']);
    });

    test('a new source stops the capture, then the redirect, on one leg',
        () async {
      await a.share();
      await b.watch();
      log.clear();
      ShareCapture.debugOpen = () async => FakeCapture('window');
      await a.act(() => a.call.switchScreenShareSource('7', windowHwnd: 7));
      expect(steps(), ['sound stop', 'redirect disarm', 'sound play window 7']);
      log.clear();
      await a.act(() => a.call.switchScreenShareSource('screen:1'));
      expect(steps(),
          ['sound stop', 'redirect arm', 'sound play screen without 77']);
      expect(b.pcs, hasLength(1));
      expect(b.hears(a), {'track'});
      sounds.single.refuses = true;
      await a.act(() => a.call.switchScreenShareSource('7', windowHwnd: 7));
      await wire.flush();
      expect(b.hears(a), {'channel'});
    });

    /// Bob's watch reaches alice, whose [gate] holds a step of the new leg.
    Future<Future<void> Function()> offering() async {
      await b.watch(settle: false);
      final ask = wire.queue.removeAt(0);
      final done =
          a.run(() => a.call.handleCallSignal('bob', ask.type, ask.payload));
      await settleSound();
      return () => done;
    }

    Future<bool> toWindow() {
      ShareCapture.debugOpen = () async => FakeCapture('window');
      return a.call.switchScreenShareSource('7', windowHwnd: 7);
    }

    void onlyTheWindow() {
      expect(b.hears(a), {'track'});
      expect([for (final s in sounds) if (s.live) FakeShareSound.where(s.capture)],
          ['window 7']);
      expect(a.pcs.last.all.first.sender.track?.id, 'window');
      expect(log, isNot(contains('channel start')));
      expect(log.last, isNot('redirect arm'));
      expect(log.lastIndexOf('redirect disarm'),
          greaterThan(log.lastIndexOf('redirect arm')));
    }

    for (final when in ['before', 'after']) {
      test('a source picked while the sound opens, $when its helper runs, is '
          'the one that leaves', () async {
        final gate = Completer<void>();
        final open = ShareSound.debugOpen!;
        ShareSound.debugOpen = (c) async {
          if (when == 'after') {
            final sound = await open(c);
            await gate.future;
            return sound;
          }
          await gate.future;
          return open(c);
        };
        await a.share();
        final offer = await offering();
        final moving = toWindow();
        await settleSound();
        gate.complete();
        await offer();
        expect(await moving, isTrue);
        await wire.flush();
        onlyTheWindow();
      });
    }

    test('so is one picked while the offer is made', () async {
      await a.share();
      final gate = Completer<void>();
      a.onLeg = (pc) => pc.offerGate = gate;
      final offer = await offering();
      expect(log, contains('sound open screen without 77'));
      expect(await toWindow(), isTrue);
      gate.complete();
      await offer();
      await wire.flush();
      onlyTheWindow();
    });

    test('and a whole screen picked meanwhile leaves without the voices',
        () async {
      a.window = 5;
      await a.share();
      final gate = Completer<void>();
      a.onLeg = (pc) => pc.offerGate = gate;
      final offer = await offering();
      expect(log, isNot(contains('redirect arm')));
      ShareCapture.debugOpen = () async => FakeCapture('screen-2');
      expect(await a.call.switchScreenShareSource('screen:2'), isTrue);
      gate.complete();
      await offer();
      await wire.flush();
      expect(b.hears(a), {'track'});
      expect(FakeShareSound.where(sounds.single.capture), 'screen without 77');
    });

    test('one window picked while the redirect arms gives it back', () async {
      await a.share();
      final arming = _Voice.armGate = Completer<void>();
      addTearDown(() => _Voice.armGate = null);
      final offer = await offering();
      expect(await toWindow(), isTrue);
      arming.complete();
      await offer();
      await wire.flush();
      onlyTheWindow();
      expect(log.where((l) => l.startsWith('sound')), ['sound open window 7'],
          reason: 'its helper runs once');
    });

    test('and one picked while an older leg closes', () async {
      await a.share();
      await b.watch();
      final gate = a.pcs.single.closeGate = Completer<void>();
      final again = a.run(() => a.call.handleCallSignal('bob', 'screen_watch',
          jsonEncode({'call_id': 'c1', 'want': true, 'viewer_width': 800,
            'viewer_height': 600, 'audio_track': true})));
      await settleSound();
      expect(await toWindow(), isTrue);
      gate.complete();
      await again;
      await wire.flush();
      onlyTheWindow();
    });

    test('also when another watch took over the offer meanwhile', () async {
      await a.share();
      await b.watch();
      Future<void> asks(int width) => a.run(() => a.call.handleCallSignal(
          'bob', 'screen_watch', jsonEncode({'call_id': 'c1', 'want': true,
            'viewer_width': width, 'viewer_height': 600, 'audio_track': true})));
      final gate = a.pcs.single.closeGate = Completer<void>();
      final first = asks(800);
      await settleSound();
      expect(await toWindow(), isTrue);
      await asks(640);
      gate.complete();
      await first;
      await wire.flush();
      onlyTheWindow();
    });

    test('Stop sharing gives it back, a refused track still stopping',
        () async {
      await a.share();
      wire.rewrite = (m) => m.type == 'screen_answer'
          ? m.payload.replaceAll('a=recvonly', 'a=inactive')
          : m.payload;
      final stopping = Completer<void>();
      final open = ShareSound.debugOpen!;
      ShareSound.debugOpen = (c) async =>
          (await open(c) as FakeShareSound)..stopGate = stopping;
      await b.watch();
      await a.call.stopScreenShare();
      expect(log, isNot(contains('redirect disarm')),
          reason: 'its helper may still run');
      stopping.complete();
      await settleSound();
      expect(log, contains('redirect disarm'));
    });

    test('Stop sharing gives it back while the share we watch still closes',
        () async {
      await a.share();
      await b.share();
      await b.watch();
      await a.watch();
      expect(log, isNot(contains('redirect disarm')));
      final gate = a.pcs.last.closeGate = Completer<void>();
      final unwatching = a.call.stopWatchingRemoteScreenShare();
      await settleSound();
      await a.call.stopScreenShare();
      expect(log, contains('redirect disarm'));
      gate.complete();
      await unwatching;
      await b.act(b.call.stopScreenShare);
    });

    test('one with no sound to capture goes to the data channel', () async {
      await a.share();
      final gate = Completer<void>();
      a.onLeg = (pc) => pc.offerGate = gate;
      final offer = await offering();
      sounds.single.refuses = true;
      expect(await toWindow(), isTrue);
      gate.complete();
      a.onLeg = null;
      await a.act(offer);
      await wire.flush();
      expect(b.hears(a), {'channel'});
      expect(b.pcs.last.playing, isEmpty);
    });

    test('Stop sharing while the sound opens keeps the voices out', () async {
      final gate = Completer<void>();
      final open = ShareSound.debugOpen!;
      ShareSound.debugOpen = (c) async {
        final sound = await open(c);
        await gate.future;
        return sound;
      };
      await a.share();
      final offer = await offering();
      await a.call.stopScreenShare();
      expect(log, isNot(contains('redirect disarm')));
      gate.complete();
      await offer();
      expect(sounds.single.disposed, isTrue);
      expect(log.last, 'redirect disarm');
    });

    test('an unwatch while an older leg still closes, too', () async {
      await a.share();
      await b.watch();
      final gate = a.pcs.single.closeGate = Completer<void>();
      final again = a.run(() => a.call.handleCallSignal('bob', 'screen_watch',
          jsonEncode({'call_id': 'c1', 'want': true, 'viewer_width': 800,
            'viewer_height': 600, 'audio_track': true})));
      await settleSound();
      await a.run(() => a.call.handleCallSignal('bob', 'screen_watch',
          jsonEncode({'call_id': 'c1', 'want': false})));
      expect(log, isNot(contains('redirect disarm')));
      gate.complete();
      await again;
      await settleSound();
      expect(log, contains('redirect disarm'));
      expect(a.pcs, hasLength(1), reason: 'nobody watches');
    });

    test('an unwatch while its capture opens leaves nothing running', () async {
      final gate = Completer<void>();
      final open = ShareSound.debugOpen!;
      ShareSound.debugOpen = (c) async {
        await gate.future;
        return open(c);
      };
      await a.share();
      await b.watch(settle: false);
      final ask = wire.queue.removeAt(0);
      final offering =
          a.run(() => a.call.handleCallSignal('bob', ask.type, ask.payload));
      await pumpEventQueue();
      await b.unwatch();
      gate.complete();
      await offering;
      await settleSound();
      expect(sounds.single.disposed, isTrue);
      expect(wire.offers, isEmpty);
      expect(log.where((l) => l.startsWith('redirect')),
          ['redirect arm', 'redirect disarm']);
    });

    test('takes the watched share\'s sound into its redirect', () async {
      final moved = <double>[];
      a.call.debugRedirectSound =
          (heard) async => moved.addAll([for (final h in heard) h.volume]);
      await b.share();
      await a.watch();
      expect(a.hears(b), {'track'});
      expect(moved, isEmpty, reason: 'nothing of ours is captured yet');
      await a.share();
      await b.watch();
      expect(moved, [0.5]);
      await a.unwatch();
      await a.watch();
      expect(moved.length, greaterThan(1), reason: 'a sound that comes later');
      await b.act(b.call.stopScreenShare);
    });
  });

  group('nothing captures after Stop sharing', () {
    Future<void> asks(int width) =>
        a.run(() => a.call.handleCallSignal('bob', 'screen_watch', jsonEncode({
              'call_id': 'c1',
              'want': true,
              'viewer_width': width,
              'viewer_height': 600,
              'audio_track': true,
            })));

    void nothingLeft() {
      expect([for (final s in sounds) s.disposed], everyElement(isTrue));
      expect([for (final pc in a.pcs) pc.closed], everyElement(isTrue));
    }

    test('when two watches came at once', () async {
      await a.share();
      await b.watch();
      final gate = a.pcs.single.closeGate = Completer<void>();
      final first = asks(800);
      await settleSound();
      await asks(640);
      gate.complete();
      await first;
      await wire.flush();
      expect(a.pcs, hasLength(2), reason: 'one leg for both');
      expect(a.pcs.last.closed, isFalse);
      await a.act(a.call.stopScreenShare);
      nothingLeft();
    });

    test('when a watch comes while Stop sharing still closes the leg', () async {
      await a.share();
      await b.watch();
      final gate = a.pcs.single.closeGate = Completer<void>();
      final ending = a.call.stopScreenShare();
      await settleSound();
      final late_ = asks(640);
      await settleSound();
      gate.complete();
      await Future.wait([ending, late_]);
      await wire.flush();
      expect(a.pcs, hasLength(1));
      nothingLeft();
    });

    for (final (what, end) in <(String, Future<void> Function())>[
      ('Stop sharing', () => a.call.stopScreenShare()),
      ('the end of the call', () => a.call.endCall()),
    ]) {
      test('when a watch comes during $what', () async {
        await a.share();
        await b.watch();
        final gate = a.pcs.single.closeGate = Completer<void>();
        final early = asks(800);
        await settleSound();
        final ending = end();
        await settleSound();
        final late_ = asks(640);
        await settleSound();
        gate.complete();
        await Future.wait([early, ending, late_]);
        await wire.flush();
        expect(a.pcs, hasLength(1));
        nothingLeft();
      });
    }
  });

  test('a watch that comes while Stop sharing runs asks for nothing later',
      () async {
    await a.share();
    await b.watch();
    final gate = a.pcs.single.closeGate = Completer<void>();
    final stopping = a.call.stopScreenShare();
    await settleSound();
    await b.unwatch();
    await b.watch();
    gate.complete();
    await stopping;
    await wire.flush();
    wire.offers.clear();
    await a.share();
    expect(a.call.state.peerWatchingMyShare, isFalse);
    expect(wire.offers, isEmpty);
    await b.watch();
    expect(b.hears(a), {'track'});
  });

  test('Stop sharing ends the capture when its leg fails to close', () async {
    final capture = FakeCapture('screen');
    ShareCapture.debugOpen = () async => capture;
    await a.share();
    await b.watch();
    (a.legs.single as _Leg).failsToClose = true;
    await a.call.stopScreenShare();
    expect(capture.stopped, isTrue);
    expect(a.call.state.isScreenSharing, isFalse);
    await wire.flush();
    expect(b.call.state.remoteScreenSharing, isFalse);
  });

  test('a Watch pressed while the old leg still closes is answered', () async {
    await a.share();
    await b.watch();
    final gate = b.pcs.single.closeGate = Completer<void>();
    final stopping = b.call.stopWatchingRemoteScreenShare();
    await pumpEventQueue();
    await b.call.watchRemoteScreenShare();
    gate.complete();
    await stopping;
    await wire.flush();
    expect(b.call.state.watchingRemoteShare, isTrue);
    expect(a.pcs.where((pc) => !pc.closed), hasLength(1));
    expect(b.hears(a), {'track'});
  });

  test('the leg we watched closes though the signal cannot leave', () async {
    await a.share();
    await b.watch();
    wire.down = true;
    await expectLater(b.call.stopWatchingRemoteScreenShare(), throwsStateError);
    wire.down = false;
    expect(b.pcs.single.closed, isTrue);
  });

  test('a call that ends leaves neither capture nor sound', () async {
    await a.share();
    await b.watch();
    log.clear();
    await a.act(a.call.endCall);
    await wire.flush();
    expect(log.first, 'sound stop');
    expect(sounds.single.disposed, isTrue);
    expect(a.pcs.single.closed, isTrue);
    expect(b.pcs.single.closed, isTrue);
    expect(log.indexOf('bob0 silence'), lessThan(log.indexOf('bob0 close')));
  });

  test('a sound that keeps failing to open comes over the data channel, '
      'whatever the picture says', () async {
    final grace = CallNotifier.shareDecryptGrace;
    CallNotifier.shareDecryptGrace = const Duration(milliseconds: 20);
    addTearDown(() => CallNotifier.shareDecryptGrace = grace);
    await a.share();
    await b.watch();
    FakeFrameCryptor of(String kind) => b.factory.made.singleWhere(
        (c) => c.receiver?.track?.kind == kind);
    await b.act(() {
      of('audio').onFrameCryptorStateChanged!(
          'x', FrameCryptorState.FrameCryptorStateDecryptionFailed);
      of('video').onFrameCryptorStateChanged!(
          'x', FrameCryptorState.FrameCryptorStateOk);
      return null;
    });
    await wire.flush();
    expect(b.pcs, hasLength(2));
    expect(b.hears(a), {'channel'});
    await b.unwatch();
    await b.watch();
    expect(b.hears(a), {'channel'}, reason: 'as long as this share lasts');
    final watch = wire.sent.lastWhere((m) => m.type == 'screen_watch');
    expect((jsonDecode(watch.payload) as Map)['audio_track'], isFalse);
    // A sharer that offers it all the same.
    await b.unwatch();
    wire.rewrite = (m) =>
        m.payload.replaceFirst('"audio_track":false', '"audio_track":true');
    await b.watch();
    wire.rewrite = null;
    expect(sections(wire.offers.last), contains(startsWith('audio')));
    expect(b.hears(a), {'channel'});
    await a.act(a.call.stopScreenShare);
    await wire.flush();
    await a.share();
    await b.watch();
    expect(b.hears(a), {'track'}, reason: 'another share, another try');
  });

  test('also once the picture spent the re-watches', () async {
    final grace = RemoteAudioGuard.unopenedGrace;
    RemoteAudioGuard.unopenedGrace = const Duration(milliseconds: 200);
    addTearDown(() => RemoteAudioGuard.unopenedGrace = grace);
    await a.share();
    await b.watch();
    for (var i = 0; i < 3; i++) {
      await b.act(() => b.legs.last.onBlind!('black'));
      await wire.flush();
    }
    expect(b.pcs, hasLength(4));
    await b.act(() => b.legs.last.onSoundUnopened!());
    await wire.flush();
    expect(b.hears(a), {'channel'});
  });

  group('a share whose connection fails', () {
    testWidgets('is asked for afresh, three times, and then given up',
        (tester) async {
      await showApp(tester);
      await tester.runAsync(() async {
        await a.share();
        await b.watch();
        for (var legs = 2; legs <= 4; legs++) {
          await b.fail();
          expect(b.pcs, hasLength(legs));
          expect(b.pcs.where((pc) => !pc.closed), hasLength(1));
          expect(b.call.state.watchingRemoteShare, isTrue);
          expect(b.hears(a), {'track'});
        }
      });
      expect(await toldOfFailedShare(tester), isFalse);
      await tester.runAsync(b.fail);
      expect(b.call.state.watchingRemoteShare, isFalse);
      expect(b.pcs, hasLength(4));
      expect(b.pcs.every((pc) => pc.closed), isTrue);
      expect(a.pcs.every((pc) => pc.closed), isTrue,
          reason: 'the sharer encodes for nobody');
      expect(await toldOfFailedShare(tester), isTrue);
    });

    test('is left alone while it may still connect', () async {
      await a.share();
      await b.watch();
      final leg = b.legs.single
        ..setupFailureGrace = const Duration(seconds: 2);
      await b.act(() => leg
        ..debugConnectionState(
            RTCPeerConnectionState.RTCPeerConnectionStateConnecting)
        ..debugConnectionState(
            RTCPeerConnectionState.RTCPeerConnectionStateFailed));
      await b.act(() => leg.debugConnectionState(
          RTCPeerConnectionState.RTCPeerConnectionStateConnected));
      await wire.flush();
      expect(b.pcs, hasLength(1));
      expect(b.hears(a), {'track'});
    });

    test('is asked for afresh too when it had connected', () async {
      await a.share();
      await b.watch();
      await b.act(() => b.legs.single
        ..debugConnectionState(
            RTCPeerConnectionState.RTCPeerConnectionStateConnected)
        ..debugConnectionState(
            RTCPeerConnectionState.RTCPeerConnectionStateFailed));
      await wire.flush();
      expect(b.pcs, hasLength(2));
      expect(b.hears(a), {'track'});
    });

    test('is left alone while it is only suspected dead', () async {
      await a.share();
      await b.watch();
      await b.act(() => b.legs.single.onDisconnected!());
      await wire.flush();
      expect(b.pcs, hasLength(1));
      expect(b.call.state.watchingRemoteShare, isTrue);
    });

    test('is not asked for twice when the sharer offered it again', () async {
      await a.share();
      await b.watch();
      await a.act(sounds.single.quit);
      await wire.flush();
      expect(b.pcs, hasLength(2));
      await b.act(() => b.legs.first
        ..setupFailureGrace = Duration.zero
        ..debugConnectionState(
            RTCPeerConnectionState.RTCPeerConnectionStateFailed));
      await wire.flush();
      expect(b.pcs, hasLength(2));
    });

    testWidgets('says nothing once the share ended', (tester) async {
      await showApp(tester);
      await tester.runAsync(() async {
        await a.share();
        await b.watch();
        for (var i = 0; i < 3; i++) {
          await b.fail();
        }
        await a.act(a.call.stopScreenShare);
        await wire.flush();
        wire.sent.clear();
        await b.fail();
      });
      expect(await toldOfFailedShare(tester), isFalse);
      expect(wire.sent, isEmpty);
    });

    testWidgets('nor once we stopped watching it', (tester) async {
      await showApp(tester);
      await tester.runAsync(() async {
        await a.share();
        await b.watch();
        for (var i = 0; i < 3; i++) {
          await b.fail();
        }
        await b.unwatch();
        wire.sent.clear();
        await b.fail();
      });
      expect(await toldOfFailedShare(tester), isFalse);
      expect(wire.sent, isEmpty);
    });
  });
}

/// Each media section of [sdp] by kind.
List<String> sections(String sdp) =>
    [for (final part in sdp.split('m=').skip(1)) part.split(' ').first];

extension on Map<Object?, Object?> {
  String toJson() => jsonEncode(this);
}

typedef _Msg = ({String from, String to, String type, String payload});

class _Call {
  _Call(this.log);
  final List<String> log;
  final sides = <String, _Side>{};
  final queue = <_Msg>[];
  final offers = <String>[];
  final sent = <_Msg>[];
  String Function(_Msg m)? rewrite;

  /// The node is gone: sending throws.
  bool down = false;

  /// Types that never arrive.
  Set<String> drop = {};

  /// An offer arrives after the candidates sent behind it.
  bool offerLast = false;

  _Side side(String id, String peer) => sides[id] = _Side(id, peer, this);

  void post(String to, String type, String payload) {
    if (type == 'screen_offer') {
      offers.add((jsonDecode(payload) as Map)['sdp'] as String);
    }
    final m = (
      from: to == 'alice' ? 'bob' : 'alice',
      to: to,
      type: type,
      payload: payload,
    );
    sent.add(m);
    if (!drop.contains(type)) queue.add(m);
  }

  Future<void> flush() async {
    for (var quiet = 0; quiet < 3;) {
      await pumpEventQueue();
      await Future<void>.delayed(const Duration(milliseconds: 3));
      if (queue.isEmpty) {
        quiet++;
        continue;
      }
      quiet = 0;
      final behind = queue.first.type == 'screen_offer' && offerLast
          ? queue.indexWhere((m) => m.type == 'screen_ice')
          : -1;
      final m = queue.removeAt(behind < 0 ? 0 : behind);
      await sides[m.to]!
          .call
          .handleCallSignal(m.from, m.type, rewrite?.call(m) ?? m.payload);
    }
    await settleSound();
  }
}

class _Side {
  _Side(this.id, String peer, this.wire) {
    container = ProviderContainer(overrides: [
      callProvider.overrideWith(() => _InCall(peer, wire.log)),
      deviceLinkProvider.overrideWith(_Links.new),
      webRtcProvider.overrideWith(() => _Dc(dc)),
      audioInputDeviceProvider.overrideWith(_NoInput.new),
      audioOutputDeviceProvider.overrideWith(_NoOutput.new),
    ]);
    call = container.read(callProvider.notifier)
      ..debugArmEveryShare = true
      ..debugDmShareLegFactory = _leg
      ..debugShareCryptorFactory = factory;
  }
  final String id;
  final _Call wire;
  late final ProviderContainer container;
  late final CallNotifier call;
  late final factory = FakeFrameCryptorFactory(calls: wire.log);
  late final dc = _FakeWebRtc(this);
  final pcs = <SharePc>[];
  final legs = <ScreenShareService>[];

  /// Sees each new connection before anything uses it.
  void Function(SharePc pc)? onLeg;
  _Channel? channel;

  /// The window it shares; 0 = a whole screen, which arms the voice redirect.
  int window = 5;

  /// Runs 0.15.2: its watch says nothing of the track.
  bool old = false;

  void key(String hex) =>
      // ignore: invalid_use_of_protected_member, invalid_use_of_visible_for_testing_member
      call.state = call.state.copyWith(sframeKey: hex);

  ScreenShareService _leg() {
    final pc = SharePc('$id${pcs.length}', wire.log);
    pcs.add(pc);
    onLeg?.call(pc);
    final leg = _Leg(id);
    legs.add(leg);
    return leg
      ..debugPeerConnectionFactory = ((_) async => pc)
      ..debugRendererFactory = _Renderer.new
      ..debugAudioStarter = (onPacket) async {
        wire.log.add('channel start');
        return channel = _Channel(wire.log, onPacket);
      };
  }

  Future<T> run<T>(Future<T> Function() step) => step();

  Future<void> act(FutureOr<Object?> Function() step) async {
    await step();
    await Future<void>.delayed(const Duration(milliseconds: 60));
    await settleSound();
  }

  Future<void> share() async {
    await call.startScreenShare(
        sourceId: 'screen:0',
        width: 1920,
        height: 1080,
        fps: 30,
        windowHwnd: window,
        shareAudio: true);
    await wire.flush();
  }

  Future<void> watch({bool settle = true}) async {
    if (old) ShareSoundSupport.debugOverride = false;
    await call.watchRemoteScreenShare();
    ShareSoundSupport.debugOverride = true;
    if (settle) await wire.flush();
  }

  Future<void> unwatch() async {
    await call.stopWatchingRemoteScreenShare();
    await wire.flush();
  }

  /// Its newest leg finds no route to the other end.
  Future<void> fail() async {
    await act(() => legs.last
      ..setupFailureGrace = Duration.zero
      ..debugConnectionState(
          RTCPeerConnectionState.RTCPeerConnectionStateFailed));
    await wire.flush();
  }

  Set<String> hears(_Side sharer) {
    dc.got.clear();
    if (sharer.channel?.stopped == false) sharer.channel!.emit();
    return {
      if (pcs.any((pc) => !pc.closed && pc.loudest > 0)) 'track',
      if (dc.got.isNotEmpty && call.acceptsShareAudioFrom(sharer.id)) 'channel',
    };
  }
}

/// As on Windows, a sender takes no new size: each one means another offer.
class _Leg extends ScreenShareService {
  _Leg(String id) : super(localPeerId: id, iceServers: const {});
  @override
  Future<bool> updateResolutionCap(int maxWidth, int maxHeight) async => false;

  bool failsToClose = false;
  @override
  Future<void> close() async {
    await super.close();
    if (failsToClose) throw StateError('native: its sound did not stop');
  }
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

class _InCall extends CallNotifier {
  _InCall(this.peer, this.log);
  final String peer;
  final List<String> log;
  @override
  CallState build() => CallState(
        status: CallStatus.active,
        peerId: peer,
        callId: 'c1',
        direction: CallDirection.outgoing,
        sframeKey: 'aa' * 32,
      );
  @override
  VoiceService createVoiceService() => _Voice(log);
}

class _Voice extends VoiceService {
  _Voice(this.log) : super(localPeerId: 'me');
  final List<String> log;

  /// The redirect arms only once this opens.
  static Completer<void>? armGate;
  @override
  Future<int> startVoiceRedirect() async {
    await armGate?.future;
    log.add('redirect arm');
    return 77;
  }

  @override
  Future<void> stopVoiceRedirect() async => log.add('redirect disarm');
  @override
  Future<void> endCall() async {}
  @override
  void setMuted(bool muted, {bool force = false}) {}
}

class _Links extends DeviceLinkNotifier {
  @override
  DeviceLinkState build() => const DeviceLinkState(links: {});
}

class _NoInput extends AudioInputDeviceNotifier {
  @override
  Future<String?> build() async => null;
}

class _NoOutput extends AudioOutputDeviceNotifier {
  @override
  Future<String?> build() async => null;
}

class _Dc extends WebRtcNotifier {
  _Dc(this.service_);
  final WebRtcService service_;
  @override
  WebRtcService get service => service_;
}

class _FakeWebRtc extends WebRtcService {
  _FakeWebRtc(this.me) : super(localPeerId: me.id, iceServers: const {});
  final _Side me;
  final got = <String>[];
  @override
  bool hasPeerChannel(String peerId) => true;
  @override
  void sendScreenAudio(String peerId, Uint8List payload) =>
      me.wire.sides[peerId]?.dc.got.add(me.id);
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
  static late _Call wire;

  @override
  bool crateApiNetworkPeerLegRelayOnly(
          {required String localMaster, required String peerId}) =>
      false;
  @override
  Future<void> crateApiNetworkCallSendSignal({
    required String peerId,
    required String signalType,
    required String payload,
  }) {
    if (wire.down) throw StateError('no node');
    return Future.sync(() => wire.post(peerId, signalType, payload));
  }
  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
