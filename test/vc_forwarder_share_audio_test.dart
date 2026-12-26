import 'dart:async';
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

/// Issue #135. A viewer the sharer routed through a media forwarder got the
/// video and no share audio: the audio capture lived on the direct video leg,
/// which a forwarder-served viewer never has. The share now runs ONE capture,
/// and each packet goes from the sharer over its own data channel to every
/// current watcher it serves, whatever carries that watcher's video.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() {
    RustLib.initMock(api: api);
    SoundService.enabled = false;
  });
  setUp(() {
    api.assigns.clear();
    api.offers.clear();
    api.watchRoutes.clear();
    api.attaches.clear();
    api.detaches.clear();
    api.registers.clear();
    api.watches.clear();
    api.direct.clear();
    api.events.clear();
    api.registerPayloads.clear();
  });

  Future<_Rig> sharing({
    Map<String, ScreenShareService> direct = const {},
    Map<String, ScreenShareService> peerBranches = const {},
    Set<String> audioConnected = const {},
    bool shareAudio = true,
    bool startAudio = true,
    bool vps = true,
    Set<String> friends = const {},
  }) async {
    final dc = _Dc();
    api.direct.addAll(friends);
    final c = ProviderContainer(
      overrides: [
        voiceChannelProvider.overrideWith(_SharingRoom.new),
        webRtcProvider.overrideWith(() => dc),
        forwarderInfoProvider.overrideWith(vps ? _Vps.new : _NoVps.new),
      ],
    );
    addTearDown(c.dispose);
    final vc = c.read(voiceChannelProvider.notifier);
    // Runs before the dispose: no capture watchdog outlives the test.
    addTearDown(vc.stopScreenShare);
    final audio = _Audio();
    vc.debugShareAudioStarter = audio.start;
    vc.debugDirectLegFactory = _Leg.new;
    // Built, or the viewers it was for go back to direct legs.
    vc.debugIngestLegFactory = _Leg.new;
    vc.debugAdoptCall(
      await _keyedMesh(),
      captureStream: _Capture(),
      forwarderIngests: peerBranches,
      peerForwarders: peerBranches.keys.toSet(),
      audioConnected: audioConnected,
    );
    vc.debugAdoptShare(
      originPeer: 'me-device',
      shareAudio: shareAudio,
      outgoingShares: direct,
    );
    if (shareAudio && startAudio) await vc.debugStartShareAudio();
    return _Rig(vc, audio, dc.fake);
  }

  Future<void> watch(
    VoiceChannelNotifier vc,
    String viewer, {
    bool want = true,
    String route = '',
    bool fwdCapable = false,
    String? refused,
    (int, int)? display,
  }) => vc.handleSignal(
    viewer,
    'screen_watch',
    jsonEncode({
      'want': want,
      'route': route,
      'fwd_capable': fwdCapable,
      'refused': ?refused,
      'viewer_width': ?display?.$1,
      'viewer_height': ?display?.$2,
    }),
    'srv',
    'vc',
  );

  // HOL-SEC-237, T7-DMLANE3: a trust move reaches the share legs already open.
  group('when who we trust moves', () {
    test('our direct share to a member no longer trusted is offered again',
        () async {
      final ex = _Leg();
      final kept = _Leg();
      final r = await sharing(
        direct: {'f1-device': ex, 'f2-device': kept},
        friends: {'f1-device', 'f2-device'},
      );
      api.direct.remove('f1-device');
      r.vc.debugRejudgeLegs();
      await pumpEventQueue();
      expect(ex.closes, 1, reason: 'the direct leg kept checking our sockets');
      expect(api.offers, ['f1-device']);
      expect(r.vc.debugDirectLeg('f1-device'), isNot(same(ex)));
      expect(kept.closes, 0, reason: 'a leg that still fits is left alone');
    });
  });

  // HOL-SEC-237 fan-out: the sharer uploads once wherever a leg allows it.
  group('fan-out under the per-peer policy', () {
    test('strangers on a relayed path all ride the ONE infra branch', () async {
      final r = await sharing();
      for (final v in ['s1', 's2', 's3', 's4']) {
        await watch(r.vc, v, route: 'relay');
      }
      expect(api.assigns, {
        's1': 'fwd-vps',
        's2': 'fwd-vps',
        's3': 'fwd-vps',
        's4': 'fwd-vps',
      });
      expect(api.offers, isEmpty, reason: 'no per-viewer copy from us');
      expect(api.registers.toSet(), {'fwd-vps'});
    });

    test(
      'friends forward for each other without the opt-in: two copies at most',
      () async {
        final r = await sharing(
          friends: {'f1', 'f2', 'f3', 'f4', 'f5'},
          audioConnected: {'f1', 'f2', 'f3', 'f4', 'f5'},
        );
        for (final v in ['f1', 'f2', 'f3', 'f4', 'f5']) {
          await watch(
            r.vc,
            v,
            route: 'direct',
            fwdCapable: true,
          );
        }
        // One direct copy and one branch ingest, whatever the room's size.
        expect(api.offers, ['f1', 'f3']);
        expect(api.assigns['f2'], 'f1', reason: 'f1 is promoted');
        expect(api.assigns['f4'], 'f1');
        expect(api.assigns['f5'], 'f1');
        expect(api.registers.toSet(), {'f1'});
      },
    );

    test(
      "a friend's machine carries a viewer that is its friend too",
      () async {
        final r = await sharing(friends: {'f1'}, audioConnected: {'f1'});
        await watch(
          r.vc,
          'f1',
          route: 'direct',
          fwdCapable: true,
        );
        await watch(r.vc, 's1', route: 'relay');
        expect(api.assigns['s1'], 'f1');
      },
    );

    // Option A (Dec 20): a viewer's list of relayed members never leaves its
    // device; it refuses the one forwarder we name and we pick again at once.
    test('a viewer that refuses our forwarder is moved on at once', () async {
      final r = await sharing(friends: {'f1'}, audioConnected: {'f1'});
      await watch(r.vc, 'f1', route: 'direct', fwdCapable: true);
      await watch(r.vc, 's1', route: 'relay');
      expect(api.assigns['s1'], 'f1', reason: 'we know nothing of its list');

      await watch(r.vc, 's1', route: 'direct_failed', refused: 'f1');
      expect(api.assigns['s1'], 'fwd-vps');

      // Named again later, the refused forwarder stays out of its picks.
      await watch(r.vc, 's1', route: 'relay');
      expect(api.assigns['s1'], 'fwd-vps');
    });

    test('a refusal costs no rung of the failure ladder', () async {
      final r = await sharing(
        friends: {'f1', 'f2'},
        audioConnected: {'f1', 'f2', 's1'},
      );
      await watch(r.vc, 'f1', route: 'direct', fwdCapable: true);
      await watch(r.vc, 'f2', route: 'direct', fwdCapable: true);
      await watch(r.vc, 's1', route: 'relay');
      final first = api.assigns['s1']!;
      expect(first, isIn(['f1', 'f2']));

      await watch(r.vc, 's1', route: 'direct_failed', refused: first);
      final second = api.assigns['s1']!;
      expect(second, isIn(['f1', 'f2']));
      expect(second, isNot(first));

      await watch(r.vc, 's1', route: 'direct_failed', refused: second);
      expect(
        api.assigns['s1'],
        'fwd-vps',
        reason: "two refusals are not two failures: the relay's forwarder is next",
      );
      expect(api.offers, isNot(contains('s1')));
    });

    test('a refusal of an assignment we replaced leaves the viewer be', () async {
      final r = await sharing(
        friends: {'f1', 'f2'},
        audioConnected: {'f1', 'f2'},
      );
      await watch(r.vc, 'f1', route: 'direct', fwdCapable: true);
      await watch(r.vc, 'f2', route: 'direct', fwdCapable: true);
      await watch(r.vc, 's1', route: 'relay');
      final riding = api.assigns['s1']!;
      final other = riding == 'f1' ? 'f2' : 'f1';
      api.assigns.clear();

      // A late refusal of another forwarder, and one naming nobody we hold.
      await watch(r.vc, 's1', route: 'direct_failed', refused: other);
      await watch(r.vc, 's1', route: 'direct_failed', refused: 'nobody');
      expect(api.assigns, isEmpty, reason: 's1 still rides $riding');
      expect(api.offers, isNot(contains('s1')));
      expect(
        r.vc.debugFwdRefusalsOf('s1'),
        {other},
        reason: 'only a forwarder we could have named is kept',
      );

      // The refused one is still never named to it.
      await watch(r.vc, 's1', route: 'direct_failed', refused: riding);
      expect(api.assigns['s1'], 'fwd-vps');
    });

    test(
      'past the direct copy a viewer goes to the infra branch, started now',
      () async {
        final r = await sharing(audioConnected: {'v1', 'v2', 'v3'});
        for (final v in ['v1', 'v2', 'v3']) {
          await watch(r.vc, v, route: 'direct');
        }
        expect(api.offers, ['v1']);
        expect(api.assigns['v2'], 'fwd-vps');
        expect(api.assigns['v3'], 'fwd-vps');
      },
    );

    // Known cost: with no forwarder on the relay, each relayed viewer needs its
    // own copy over TURN, since no member may carry it for a stranger.
    test(
      'no infra forwarder: each relayed stranger gets its own TURN copy',
      () async {
        final r = await sharing(vps: false, audioConnected: {'s1', 's2', 's3'});
        for (final v in ['s1', 's2', 's3']) {
          await watch(r.vc, v, route: 'relay');
        }
        expect(api.offers, ['s1', 's2', 's3']);
        expect(api.assigns, isEmpty);
      },
    );
  });

  test('a viewer routed through the infra forwarder hears the share', () async {
    final r = await sharing();

    await watch(r.vc, 'v1', route: 'relay');

    expect(
      api.assigns['v1'],
      'fwd-vps',
      reason: 'the relay-routed viewer rides the forwarder',
    );
    r.audio.current.emit();
    expect(r.dc.sent, [
      'v1',
    ], reason: 'audio goes straight from the sharer to the viewer');
    expect(r.audio.started, 1, reason: 'one capture serves every viewer');
  });

  test('a share with audio starts its one capture when it goes live', () async {
    final r = await sharing(startAudio: false);
    expect(r.audio.started, 0);

    await r.vc.debugFinishShareStart(armRedirect: false, shareAudio: true);

    expect(r.audio.started, 1);
    await watch(r.vc, 'v1', route: 'relay');
    r.audio.current.emit();
    expect(r.dc.sent, ['v1']);
  });

  test('an unwatch or a leave is silent from the next packet', () async {
    final r = await sharing();
    await watch(r.vc, 'v1', route: 'relay');
    await watch(r.vc, 'v2', route: 'relay');
    r.audio.current.emit();
    expect(r.dc.sent, unorderedEquals(['v1', 'v2']));

    r.dc.sent.clear();
    await watch(r.vc, 'v1', want: false);
    r.audio.current.emit();
    expect(r.dc.sent, ['v2']);

    r.dc.sent.clear();
    await r.vc.onRemotePeerLeft('v2');
    r.audio.current.emit();
    expect(r.dc.sent, isEmpty);
  });

  test(
    'an unwatch is silent at once, even while another watch is routing',
    () async {
      final slow = _Leg();
      final r = await sharing(direct: {'v2': slow});
      await watch(r.vc, 'v2', route: 'direct');
      await watch(r.vc, 'v1', route: 'relay');

      // v2's re-sent watch is mid-flight (a native cap change).
      slow.capGate = Completer<bool>();
      final v2Routing = watch(r.vc, 'v2', route: 'direct');
      await pumpEventQueue();

      await watch(r.vc, 'v1', want: false);
      r.audio.current.emit();
      expect(r.dc.sent, ['v2'], reason: 'v1 stopped watching');

      slow.capGate!.complete(true);
      await v2Routing;
    },
  );

  test(
    'moving between a direct leg and a forwarder sends each packet once',
    () async {
      final r = await sharing(audioConnected: {'v1'});
      void heardOnce() {
        r.dc.sent.clear();
        r.audio.current.emit();
        expect(r.dc.sent, ['v1']);
      }

      await watch(r.vc, 'v1', route: 'direct');
      expect(api.offers, ['v1']);
      heardOnce();

      await watch(r.vc, 'v1', route: 'relay');
      expect(api.assigns['v1'], 'fwd-vps');
      // Both the direct leg and the branch serve v1 until the viewer retires
      // the direct one: still one copy of the audio.
      heardOnce();
      r.vc.debugDirectLeg('v1')!.onDisconnected!();
      await pumpEventQueue();
      expect(r.vc.debugDirectLeg('v1'), isNull);
      heardOnce();

      // The forwarder failed for them: back onto a fresh direct leg.
      await watch(r.vc, 'v1', route: 'direct_failed');
      expect(api.offers, ['v1', 'v1']);
      heardOnce();
      expect(r.audio.started, 1);
    },
  );

  test(
    'a promoted peer forwarder keeps hearing the share it now relays',
    () async {
      final head = _Leg();
      final r = await sharing(direct: {'h': head}, friends: {'h'});
      await watch(r.vc, 'h', route: 'direct', fwdCapable: true);

      await watch(r.vc, 'v3', route: 'relay');

      expect(api.assigns['v3'], 'h', reason: 'h is promoted to serve v3');
      expect(head.closes, 1, reason: 'promotion closes the head\'s direct leg');
      r.audio.current.emit();
      expect(r.dc.sent, unorderedEquals(['h', 'v3']));
    },
  );

  test(
    // HOL-SEC-237: feeding a peer forwarder hands it our address (its legs
    // carry no ICE servers), so a stranger is never promoted by default.
    'a stranger is never promoted to carry our share',
    () async {
      final head = _Leg();
      final r = await sharing(direct: {'h': head});
      await watch(r.vc, 'h', route: 'direct', fwdCapable: true);

      await watch(r.vc, 'v3', route: 'relay');

      expect(
        api.assigns['v3'],
        'fwd-vps',
        reason: 'the stranger h would have learned our address',
      );
      expect(head.closes, 0, reason: "h keeps its direct watch");
    },
  );

  test(
    'a peer forwarder that left stops hearing the share it still relays',
    () async {
      // Presence can flap while the head's ingest leg is alive, so its branch
      // stays; the head's own watch does not.
      final r = await sharing(peerBranches: {'h': _Leg()});
      await watch(r.vc, 'h', route: 'direct', fwdCapable: true);
      r.audio.current.emit();
      expect(r.dc.sent, ['h']);

      r.dc.sent.clear();
      await r.vc.onRemotePeerLeft('h');
      r.audio.current.emit();
      expect(r.dc.sent, isEmpty, reason: 'audio needs a current watch');
    },
  );

  test(
    'a watch landing while Stop sharing runs leaves no capture behind',
    () async {
      final r = await sharing(direct: {'v0': _Leg()});
      await watch(r.vc, 'v0', route: 'direct');
      final capture = r.audio.current;

      r.audio.stopGate = Completer<void>();
      final stopping = r.vc.stopScreenShare();
      await pumpEventQueue();
      capture.emit();
      // A re-sent watch (cap change, route reprobe) arrives mid-stop.
      await watch(r.vc, 'v0', route: 'direct');
      r.audio.stopGate!.complete();
      await stopping;
      await pumpEventQueue();

      expect(
        r.audio.running,
        isEmpty,
        reason: 'the share is stopped; no system audio may still be captured',
      );
      expect(r.audio.started, 1, reason: 'the late watch starts nothing');
      capture.emit();
      expect(r.dc.sent, isEmpty);
      expect(r.vc.state.shareWatchers, isEmpty);
    },
  );

  test('a watch landing while we leave the channel starts nothing', () async {
    final r = await sharing(direct: {'v0': _Leg()});
    await watch(r.vc, 'v0', route: 'direct');
    final capture = r.audio.current;

    r.audio.stopGate = Completer<void>();
    final leaving = r.vc.leaveChannel();
    await pumpEventQueue();
    capture.emit();
    await watch(r.vc, 'v1', route: 'relay');
    r.audio.stopGate!.complete();
    await leaving;
    await pumpEventQueue();

    expect(r.audio.running, isEmpty);
    expect(r.audio.started, 1);
    expect(api.assigns, isEmpty, reason: 'the late watch was not served');
    capture.emit();
    expect(r.dc.sent, isEmpty);
  });

  test('nothing is sent while our leave is on its way to the relay', () async {
    final r = await sharing(direct: {'v0': _Leg()});
    await watch(r.vc, 'v0', route: 'direct');

    api.leaveGate = Completer<void>();
    final leaving = r.vc.leaveChannel();
    await pumpEventQueue();
    // The capture is still up until the teardown runs; the room is not ours.
    r.audio.current.emit();
    expect(r.dc.sent, isEmpty);

    api.leaveGate!.complete();
    api.leaveGate = null;
    await leaving;
  });

  test(
    'a capture still starting when the share stops is stopped, not kept',
    () async {
      final r = await sharing(startAudio: false);
      r.audio.startGate = Completer<void>();
      final starting = r.vc.debugStartShareAudio();
      await pumpEventQueue();

      await r.vc.stopScreenShare();
      r.audio.startGate!.complete();
      await starting;

      expect(r.audio.started, 1);
      expect(r.audio.running, isEmpty);
    },
  );

  test('a new share never adopts the last one\'s capture', () async {
    final r = await sharing();
    final first = r.audio.current;
    await r.vc.stopScreenShare();
    expect(first.stopped, isTrue);

    // A new share, with new capture settings.
    r.vc.debugAdoptCall(await _keyedMesh(), captureStream: _Capture());
    r.vc.debugAdoptShare(originPeer: 'me-device', shareAudio: true);
    await r.vc.debugStartShareAudio();
    await watch(r.vc, 'v1', route: 'relay');

    expect(r.audio.started, 2);
    first.emit();
    expect(r.dc.sent, isEmpty, reason: 'the old capture speaks for nobody');
    r.audio.current.emit();
    expect(r.dc.sent, ['v1']);
  });

  testWidgets('a capture that dies is restarted, a bounded number of times', (
    tester,
  ) async {
    final r = await sharing();
    await watch(r.vc, 'v1', route: 'relay');

    for (final wait in [2, 4, 8]) {
      final dead = r.audio.current..die();
      await tester.pump(Duration(seconds: wait));
      await tester.pump();
      expect(r.audio.current, isNot(same(dead)), reason: 'restarted');
      expect(dead.stopped, isTrue);
      dead.emit();
      expect(r.dc.sent, isEmpty, reason: 'a dead capture speaks for nobody');
    }
    expect(r.audio.started, 4);
    r.audio.current.emit();
    expect(r.dc.sent, ['v1']);

    r.audio.current.die();
    await tester.pump(const Duration(seconds: 60));
    expect(r.audio.started, 4, reason: 'out of restarts');
    await r.vc.stopScreenShare();
  });

  testWidgets('a capture that dies long after it started is restarted too', (
    tester,
  ) async {
    final r = await sharing();
    await tester.pump(const Duration(seconds: 2));
    await tester.pump(const Duration(seconds: 2));
    expect(r.audio.started, 1, reason: 'a live capture is left alone');

    r.audio.current.die();
    await tester.pump(const Duration(seconds: 2));
    await tester.pump();

    expect(r.audio.started, 2);
    await r.vc.stopScreenShare();
  });

  testWidgets('a capture that dies after the share stopped stays down', (
    tester,
  ) async {
    final r = await sharing();
    r.audio.current.die();
    await r.vc.stopScreenShare();

    await tester.pump(const Duration(seconds: 30));

    expect(r.audio.started, 1);
  });

  test('a share without audio starts no capture', () async {
    final r = await sharing(shareAudio: false);
    await watch(r.vc, 'v1', route: 'relay');
    expect(api.assigns['v1'], 'fwd-vps');
    expect(r.audio.started, 0);
    expect(r.vc.shareAudioTargets, isEmpty);
  });

  group('a viewer', () {
    Future<VoiceChannelNotifier> watching() async {
      final c = ProviderContainer(
        overrides: [
          voiceChannelProvider.overrideWith(_WatchingRoom.new),
          webRtcProvider.overrideWith(_Dc.new),
          forwarderInfoProvider.overrideWith(_Vps.new),
        ],
      );
      addTearDown(c.dispose);
      final vc = c.read(voiceChannelProvider.notifier);
      vc.debugAdoptCall(await _keyedMesh());
      return vc;
    }

    // HOL-SEC-237, Option A: what the watch tells the sharer.
    Future<Map<String, dynamic>> watchFrom({
      required Set<String> friends,
    }) async {
      api.direct.addAll(friends);
      final c = ProviderContainer(
        overrides: [
          voiceChannelProvider.overrideWith(_ViewingRoom.new),
          webRtcProvider.overrideWith(_Dc.new),
          forwarderInfoProvider.overrideWith(_Vps.new),
        ],
      );
      addTearDown(c.dispose);
      final vc = c.read(voiceChannelProvider.notifier);
      vc.debugAdoptCall(await _keyedMesh());
      await vc.watchScreenShare('bob');
      await pumpEventQueue();
      addTearDown(() => vc.stopWatchingScreenShare('bob'));
      return api.watches.last;
    }

    test('never names a member it keeps relayed', () async {
      // carol is a stranger and dave a friend: neither is the sharer's
      // business, or a block would show through.
      final w = await watchFrom(friends: {'dave'});
      expect(w.keys, isNot(contains('relay_with')));
      expect(w.keys, isNot(contains('refused')));
      expect(jsonEncode(w), isNot(contains('carol')));
      expect(jsonEncode(w), isNot(contains('dave')));
      expect(
        w['relay_private'],
        isFalse,
        reason: 'only Always relay keeps every peer forwarder away',
      );
    });

    test('offers to carry only for a sharer it may connect directly', () async {
      final friend = await watchFrom(friends: {'bob'});
      expect(friend['fwd_capable'], isTrue);
      api.direct.clear();
      final stranger = await watchFrom(friends: const {});
      expect(
        stranger['fwd_capable'],
        isFalse,
        reason: "serving bob's ingest would hand a stranger our address",
      );
    });

    // HOL-SEC-237: a peer forwarder's legs carry no ICE servers, so taking
    // one from a stranger would hand them our address.
    test("refuses a stranger's machine as its forwarder", () async {
      final vc = await watching();
      await vc.handleSignal(
        'bob',
        'screen_assign',
        jsonEncode({
          'origin': {'peer': 'bob', 'kind': 'screen', 'stream': 's'},
          'forwarder': 'carol',
        }),
        'srv',
        'vc',
      );
      await pumpEventQueue();

      expect(api.attaches, isEmpty, reason: 'we attached to a stranger');
      expect(api.watchRoutes, ['direct_failed']);
      expect(
        api.watches.last['refused'],
        'carol',
        reason: 'the sharer hears at once which forwarder we will not take',
      );
      expect(api.watches.last.keys, isNot(contains('relay_with')));
    });

    Future<void> assign(VoiceChannelNotifier vc, String forwarder) =>
        vc.handleSignal(
          'bob',
          'screen_assign',
          jsonEncode({
            'origin': {'peer': 'bob', 'kind': 'screen', 'stream': 's'},
            'forwarder': forwarder,
          }),
          'srv',
          'vc',
        );

    test('answers every refusal, its failure ladder spent or not', () async {
      final vc = await watching();
      for (final f in ['carol', 'erin', 'frank']) {
        await assign(vc, f);
      }
      await pumpEventQueue();
      expect(
        [for (final w in api.watches) w['refused']],
        ['carol', 'erin', 'frank'],
        reason: 'a third refusal used to go unanswered, the sharer waiting',
      );
    });

    test('a refusal leaves the forwarder it replaces', () async {
      final vc = await watching();
      await assign(vc, 'fwd-vps');
      expect(api.attaches, ['fwd-vps']);
      await assign(vc, 'carol');
      await pumpEventQueue();
      expect(
        api.detaches,
        ['fwd-vps'],
        reason: 'the sharer took us off that branch when it named carol',
      );
      expect(api.watches.last['refused'], 'carol');
    });

    test('stops answering refusals past its cap', () async {
      final vc = await watching();
      final cap = VoiceChannelNotifier.maxAssignRefusals;
      for (var i = 0; i <= cap; i++) {
        await assign(vc, 'stranger$i');
      }
      await pumpEventQueue();
      expect(api.watches.where((w) => w['refused'] != null).length, cap);
      expect(
        api.watches.last.keys,
        isNot(contains('refused')),
        reason: 'past the cap a refusal walks the failure ladder',
      );
    });

    test("takes the relay's own forwarder", () async {
      final vc = await watching();
      await vc.handleSignal(
        'bob',
        'screen_assign',
        jsonEncode({
          'origin': {'peer': 'bob', 'kind': 'screen', 'stream': 's'},
          'forwarder': 'fwd-vps',
        }),
        'srv',
        'vc',
      );
      await pumpEventQueue();

      expect(api.attaches, ['fwd-vps']);
      expect(api.watchRoutes, isNot(contains('direct_failed')));
    });

    test('plays a forwarded share\'s audio only from its sharer', () async {
      final vc = await watching();
      await vc.handleSignal(
        'bob',
        'screen_assign',
        jsonEncode({
          'origin': {'peer': 'bob', 'kind': 'screen', 'stream': 's'},
          'forwarder': 'fwd-vps',
        }),
        'srv',
        'vc',
      );

      expect(vc.acceptsShareAudioFrom('bob'), isTrue);
      expect(
        vc.acceptsShareAudioFrom('fwd-vps'),
        isFalse,
        reason: 'the forwarder never speaks for the share',
      );
      expect(vc.acceptsShareAudioFrom('mallory'), isFalse);
    });
  });

  group('the general data channel', () {
    ({_Dc dc, WebRtcNotifier n}) dialer() {
      final dc = _Dc();
      final c = ProviderContainer(
        overrides: [
          webRtcProvider.overrideWith(() => dc),
          forwarderInfoProvider.overrideWith(_Vps.new),
        ],
      );
      addTearDown(c.dispose);
      return (dc: dc, n: c.read(webRtcProvider.notifier));
    }

    test('is never dialled to the relay\'s media forwarder', () async {
      final d = dialer();
      await d.n.ensureConnection('fwd-vps');
      await d.n.ensureConnection('alice');
      expect(d.dc.fake.dialled, [
        'alice',
      ], reason: 'the forwarder is no friend or co-member; Rust refuses it');
    });
  });

  // m1-fps: q encoding beside the full layer makes libwebrtc pause the full
  // layer on a small estimate dip, and the forwarder froze its viewers ~2.8 s.
  group('the ingest low layer', () {
    Future<(_Rig, List<_Ingest>)> relayed({
      Map<String, ScreenShareService> direct = const {},
      Set<String> friends = const {},
    }) async {
      final r = await sharing(direct: direct, friends: friends);
      final made = <_Ingest>[];
      r.vc.debugIngestLegFactory = () {
        final i = _Ingest(api.events);
        made.add(i);
        return i;
      };
      return (r, made);
    }

    test('stays off while every branch viewer rides the full layer', () async {
      final (r, made) = await relayed();
      await watch(r.vc, 'big', route: 'relay', display: (1920, 1080));
      expect(made, hasLength(1));
      expect(made.single.lowWanted, isFalse);
    });

    test('goes on before the register names a low viewer, off when it leaves',
        () async {
      final (r, made) = await relayed();
      await watch(r.vc, 'big', route: 'relay', display: (1920, 1080));
      api.events.clear();
      await watch(r.vc, 'small', route: 'relay', display: (800, 450));
      expect(api.events, ['low:true', 'register'],
          reason: 'q must flow before the forwarder serves it to a viewer');
      await watch(r.vc, 'small', want: false);
      expect(made.single.lowWanted, isFalse);
    });

    test('a register held by the q change never re-allows a viewer removed '
        'meanwhile', () async {
      final (r, made) = await relayed();
      await watch(r.vc, 'big', route: 'relay', display: (1920, 1080));
      await watch(r.vc, 'v2', route: 'relay', display: (1920, 1080));
      expect(made, hasLength(1));
      final gate = Completer<void>();
      made.single.gate = gate;
      api.events.clear();
      final pending = watch(r.vc, 'small', route: 'relay', display: (800, 450));
      await pumpEventQueue();
      await watch(r.vc, 'v2', want: false);
      gate.complete();
      await pending;
      await pumpEventQueue();
      expect(api.registerPayloads.last['allowed_viewers'], isNot(contains('v2')),
          reason: 'the forwarder takes the last register whole: v2 was '
              'de-authorized by fwd_stream_auth and is allowed again');
      expect(api.registerPayloads.last['low_viewers'], ['small']);
    });

    test('a register asks the platform nothing when q is already right',
        () async {
      final (r, made) = await relayed();
      await watch(r.vc, 'big', route: 'relay', display: (1920, 1080));
      await watch(r.vc, 'small', route: 'relay', display: (800, 450));
      api.events.clear();
      await watch(r.vc, 'small2', route: 'relay', display: (800, 450));
      expect(api.events, ['register']);
    });

    test('goes off once the rebalancer moves its last low viewer away',
        () async {
      final (r, made) =
          await relayed(direct: {'h': _Leg()}, friends: {'h'});
      await watch(r.vc, 'big', route: 'relay', display: (1920, 1080));
      await watch(r.vc, 'small', route: 'relay', display: (800, 450));
      final vps = made.single;
      expect(vps.lowWanted, isTrue);
      await watch(r.vc, 'h', route: 'direct', fwdCapable: true);
      expect(api.assigns['small'], 'h', reason: 'the rebalancer moved it');
      expect(vps.lowWanted, isFalse,
          reason: 'no viewer left on the infra branch rides q');
    });

    test('stays on for a low viewer whose display grew', () async {
      final (r, made) = await relayed();
      await watch(r.vc, 'big', route: 'relay', display: (1920, 1080));
      await watch(r.vc, 'small', route: 'relay', display: (800, 450));
      await watch(r.vc, 'small', route: 'relay', display: (1920, 1080));
      expect(made.single.lowWanted, isTrue,
          reason: 'its attached egress keeps riding q until it leaves');
    });
  });
}

class _Rig {
  _Rig(this.vc, this.audio, this.dc);
  final VoiceChannelNotifier vc;
  final _Audio audio;
  final _FakeWebRtc dc;
}

/// Records every share-audio capture the provider starts.
class _Audio {
  final all = <_Capt>[];
  Completer<void>? startGate;
  Completer<void>? stopGate;

  int get started => all.length;
  _Capt get current => all.last;
  Iterable<_Capt> get running => all.where((c) => !c.stopped);

  Future<ShareAudioCapture?> start(void Function(Uint8List) onPacket) async {
    final capture = _Capt(this, onPacket);
    all.add(capture);
    await startGate?.future;
    return capture;
  }
}

class _Capt implements ShareAudioCapture {
  _Capt(this.owner, this.onPacket);
  final _Audio owner;
  final void Function(Uint8List) onPacket;
  bool stopped = false;
  bool _alive = true;

  void emit() => onPacket(Uint8List(4));

  /// The capturer process exits on its own.
  void die() => _alive = false;

  @override
  bool get isActive => _alive && !stopped;

  @override
  Future<void> stop() async {
    await owner.stopGate?.future;
    stopped = true;
  }
}

class _Api implements RustLibApi {
  final assigns = <String, String>{};
  final offers = <String>[];
  final watchRoutes = <String>[];
  final attaches = <String>[];
  final detaches = <String>[];
  final registers = <String>[];
  final watches = <Map<String, dynamic>>[];

  /// Peers Rust's verdict lets connect directly (friends); everyone else is
  /// relayed, as by default.
  final direct = <String>{};

  @override
  bool crateApiNetworkPeerLegRelayOnly({
    required String localMaster,
    required String peerId,
  }) => !direct.contains(peerId);

  @override
  Future<void> crateApiNetworkForwarderSendSignal({
    required String forwarderPeerId,
    required String signalType,
    required String payload,
  }) async {
    if (signalType == 'fwd_attach') attaches.add(forwarderPeerId);
    if (signalType == 'fwd_detach') detaches.add(forwarderPeerId);
    if (signalType == 'fwd_stream_register') {
      registers.add(forwarderPeerId);
      events.add('register');
      registerPayloads.add((jsonDecode(payload) as Map).cast<String, dynamic>());
    }
    if (signalType == 'fwd_stream_auth') {
      events.add('auth:$payload');
    }
  }

  /// Registers and low-layer changes, in the order they happened.
  final events = <String>[];
  final registerPayloads = <Map<String, dynamic>>[];

  Completer<void>? leaveGate;

  @override
  Future<void> crateApiNetworkVoiceChannelLeave({
    required String serverId,
    required String channelId,
  }) async {
    await leaveGate?.future;
  }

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
    if (signalType == 'screen_watch') {
      final v = (jsonDecode(payload) as Map).cast<String, dynamic>();
      watchRoutes.add(v['route'] as String? ?? '');
      watches.add(v);
    }
    if (signalType == 'screen_assign') {
      assigns[peerId] = (jsonDecode(payload) as Map)['forwarder'] as String;
    }
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
      ? Future<void>.value()
      : super.noSuchMethod(invocation);
}

Future<VoiceChannelService> _keyedMesh() async {
  final mesh = _Mesh();
  final sframe = FrameCryptorService(factory: FakeFrameCryptorFactory());
  await sframe.init();
  await sframe.rotateKey(1, Uint8List(32));
  mesh.frameCryptor = sframe;
  return mesh;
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

class _WatchingRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
    currentServerId: 'srv',
    currentChannelId: 'vc',
    currentChannelName: 'room',
    peerScreenSharing: {'bob': true},
    watchingScreenShares: {'bob'},
  );
}

class _ViewingRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
    currentServerId: 'srv',
    currentChannelId: 'vc',
    currentChannelName: 'room',
    peerScreenSharing: {'bob': true},
    participants: {
      'srv': {
        'vc': {'bob', 'carol', 'dave'},
      },
    },
  );
}

class _Vps extends ForwarderInfoNotifier {
  @override
  ForwarderInfo build() => const ForwarderInfo(peerId: 'fwd-vps', online: true);
}

class _Dc extends WebRtcNotifier {
  final fake = _FakeWebRtc();
  @override
  WebRtcService get service => fake;
}

class _FakeWebRtc extends WebRtcService {
  _FakeWebRtc() : super(localPeerId: 'me-device', iceServers: const {});
  final sent = <String>[];
  final dialled = <String>[];

  @override
  void sendScreenAudio(String peerId, Uint8List payload) => sent.add(peerId);

  @override
  bool hasPeerChannel(String peerId) => false;

  @override
  Future<void> connectToPeer(String peerId) async => dialled.add(peerId);
}

class _Mesh extends VoiceChannelService {
  _Mesh() : super(localPeerId: 'me', iceServers: const {});

  @override
  Future<void> onPeerLeftMyChannel(String peerId) async {}

  @override
  Future<void> closeAll() async {}
}

/// A forwarder ingest leg that records the low layer it was told to run.
class _Ingest extends ScreenShareService {
  _Ingest(this.events) : super(localPeerId: 'me', iceServers: const {});
  final List<String> events;
  bool? lowWanted;
  Completer<void>? gate;

  Future<void>? _inFlight;

  @override
  bool lowLayerSettled(bool wanted) =>
      (lowWanted ?? true) == wanted && _inFlight == null;

  @override
  Future<void> setLowLayerWanted(bool wanted) async {
    final change = () async {
      await gate?.future;
      lowWanted = wanted;
      events.add('low:$wanted');
    }();
    _inFlight = change;
    await change;
    if (identical(_inFlight, change)) _inFlight = null;
  }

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
  }) async => 'v=0';

  @override
  Future<String?> gatheredLocalSdp({
    Duration timeout = const Duration(seconds: 10),
  }) async => 'v=0';

  @override
  Future<void> close() async {}
}

/// A direct video leg; [capGate] holds a live cap change mid-flight.
class _Leg extends ScreenShareService {
  _Leg() : super(localPeerId: 'me', iceServers: const {});
  int closes = 0;
  Completer<bool>? capGate;

  @override
  Future<bool> updateResolutionCap(int maxWidth, int maxHeight) async =>
      capGate == null ? true : await capGate!.future;

  @override
  Future<String> createOfferFromStream(
    MediaStream stream, {
    int maxWidth = 1920,
    int maxHeight = 1080,
    int fps = 60,
    ScreenContentProfile profile = ScreenContentProfile.motion,
    bool simulcast = false,
    MediaStreamTrack? sound,
  }) async => 'v=0';

  @override
  Future<String?> gatheredLocalSdp({
    Duration timeout = const Duration(seconds: 10),
  }) async => 'v=0';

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
  }) => throw UnimplementedError();

  @override
  // ignore: deprecated_member_use
  Future<void> getMediaTracks() => throw UnimplementedError();
}

class _NoVps extends ForwarderInfoNotifier {
  @override
  ForwarderInfo build() => const ForwarderInfo(peerId: '', online: false);
}
