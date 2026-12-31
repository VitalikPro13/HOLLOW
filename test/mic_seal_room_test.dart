import 'dart:async';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/link_resilience.dart';
import 'package:hollow/src/core/services/mic_seal.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// Our microphone in a voice room is, toward each member, sealed by SFrame or
/// on no sender of that leg (HOL-SEC-332): one leg that cannot be sealed
/// silences nobody else.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final wire = WireApi();
  setUpAll(() => RustLib.initMock(api: wire));

  late VoiceChannelService a, b;
  late Map<String, VoiceChannelService> members;
  late FakeFrameCryptorFactory nativeA, nativeB;
  final built = <FakeJsepPc>[];

  FakeJsepPc legOf(String n) =>
      built.lastWhere((p) => p.name.startsWith('$n#'));
  Iterable<FakeJsepTransceiver> micsOn(FakeJsepPc leg) => leg.live.where(
    (t) => t.kind == 'audio' && t.sender.track != null && !t.stopping,
  );
  int offers(String who) =>
      wire.sent.where((m) => m.from == who && m.type == 'reneg_offer').length;

  // Released first in tearDown: a teardown waits for what a failed test holds.
  final gates = <Completer<void>>[];
  Completer<void> held() {
    final gate = Completer<void>();
    gates.add(gate);
    return gate;
  }

  setUp(() async {
    // Long: only the group about them waits for a retry.
    MicSealTries.spacing = const [Duration(minutes: 1)];
    FakeJsepPc.modelReceivers = true;
    mockNativeMic();
    wire.queue.clear();
    wire.sent.clear();
    built.clear();
    wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
    nativeA = FakeFrameCryptorFactory();
    nativeB = FakeFrameCryptorFactory();
    a = newMember('a', built)..debugCryptorFactory = nativeA;
    b = newMember('b', built)..debugCryptorFactory = nativeB;
    members = {'a': a, 'b': b};
    await a.startAudio('srv', 'vc');
    await b.startAudio('srv', 'vc');
  });
  tearDown(() async {
    for (final gate in gates) {
      if (!gate.isCompleted) gate.complete();
    }
    gates.clear();
    await a.closeAll();
    await b.closeAll();
    FakeJsepPc.modelReceivers = false;
  });

  Future<void> key([int epoch = 1]) async {
    await a.setSframeKey(epoch, Uint8List(32));
    await b.setSframeKey(epoch, Uint8List(32));
  }

  Future<void> connect() async {
    await a.connectToPeer('b');
    await pump(wire, members);
  }

  void unsealable() => nativeA.failSender = (s) => s.track?.kind == 'audio';

  /// Microphones of a's native may send now with no cryptor on them.
  List<String> inClear() => [
    for (final leg in built.where((p) => p.name.startsWith('a') && !p.closed))
      for (final t in micsOn(leg))
        if ((t.current == TransceiverDirection.SendRecv ||
                t.current == TransceiverDirection.SendOnly) &&
            t.sender.track!.enabled &&
            !nativeA.seals(t.sender))
          '${leg.name} ${t.sender.track!.id}',
  ];

  /// Looks at [inClear] every millisecond while [body] runs.
  Future<Set<String>> clearDuring(Future<void> Function() body) async {
    final seen = <String>{};
    final watch = Timer.periodic(
      const Duration(milliseconds: 1),
      (_) => seen.addAll(inClear()),
    );
    await body();
    await Future<void>.delayed(const Duration(milliseconds: 30));
    watch.cancel();
    return seen..addAll(inClear());
  }

  void expectHeard(String when) {
    final mic = micsOn(legOf('a')).single;
    expect(
      legOf('a').deliversTo(legOf('b'), mic.sender.track!.id!),
      isTrue,
      reason: when,
    );
    expect(nativeA.seals(mic.sender), isTrue, reason: 'sealed, $when');
  }

  void expectHeardOn(FakeJsepPc leg) {
    final mic = micsOn(leg).single;
    expect(leg.deliversTo(legOf('b'), mic.sender.track!.id!), isTrue);
    expect(nativeA.seals(mic.sender), isTrue);
  }

  /// Another member's leg, with the microphone on it, sealed.
  Future<FakeJsepPc> other(String peer) async {
    unawaited(a.connectToPeer(peer));
    for (var i = 0; i < 100; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 2));
      if (wire.queue.any((m) => m.to == peer)) break;
    }
    wire.queue.removeWhere((m) => m.to == peer);
    return a.pcFor(peer)! as FakeJsepPc;
  }

  test('a normal join is heard from its first negotiation, sealed', () async {
    await key();
    expect(await clearDuring(connect), isEmpty);
    expectHeard('at the start');
    expect(offers('a') + offers('b'), 0);
    expect(nativeA.made.where((c) => c.sender != null), hasLength(1));
  });

  test('before the room has a key nothing goes out in clear, and the key alone '
      'opens the voice', () async {
    expect(await clearDuring(connect), isEmpty);
    final sender = micsOn(legOf('a')).single.sender;
    await key(5);
    await pump(wire, members);
    expectHeard('with the key');
    expect(micsOn(legOf('a')).single.sender, same(sender));
    expect(offers('a') + offers('b'), 0, reason: 'a key costs no negotiation');
    final tx = nativeA.made.where((c) => c.sender != null).single;
    expect(tx.slot, 5, reason: 'on the key\'s own slot');
  });

  test('with no key there is no cryptor failure to heal', () async {
    final seen = <String>[];
    a.onSframeCryptorState = (peer, kind, isReceiver, _) =>
        seen.add('$peer $kind $isReceiver');
    await connect();
    final tx = nativeA.made.where((c) => c.sender != null).firstOrNull;
    tx?.onFrameCryptorStateChanged!(
      tx.participantId,
      FrameCryptorState.FrameCryptorStateMissingKey,
    );
    expect(seen, isEmpty);
    await key();
    tx?.onFrameCryptorStateChanged!(
      tx.participantId,
      FrameCryptorState.FrameCryptorStateMissingKey,
    );
    expect(seen, ['b audio false']);
  });

  group('a microphone that cannot be sealed is on no sender of that leg:', () {
    for (final dials in [true, false]) {
      test('as we ${dials ? 'dial' : 'answer'}', () async {
        await key();
        unsealable();
        nativeB.failSender = nativeA.failSender;
        expect(await clearDuring(connect), isEmpty);
        expect(micsOn(legOf(dials ? 'a' : 'b')), isEmpty);
      });
    }

    test('one nobody sealed, as the key lands', () async {
      await connect();
      await a.frameCryptor!.disableSender('b');
      unsealable();
      await key();
      expect(micsOn(legOf('a')), isEmpty);
    });

    test('after a microphone switch, and the others hear us on', () async {
      await key();
      await connect();
      final c = await other('c');
      final toB = built.firstWhere((p) => p.name == 'a#0');
      nativeA.failSender = (s) =>
          s.track?.kind == 'audio' && toB.live.any((t) => t.sender == s);
      expect(
        await clearDuring(() async {
          await a.setAudioInputDevice('dev');
          await pump(wire, members, drop: (m) => m.to == 'c');
        }),
        isEmpty,
      );
      expect(micsOn(toB), isEmpty);
      expect(micsOn(c).single.sender.track!.enabled, isTrue);
      expect(nativeA.seals(micsOn(c).single.sender), isTrue);
    });

    test('after its section was lost', () async {
      await key();
      await connect();
      unsealable();
      expect(
        await clearDuring(() async {
          for (final t in legOf('a').live) {
            t.stopping = true;
          }
          await b.setAudioInputDevice('other');
          await pump(wire, members);
        }),
        isEmpty,
      );
      expect(micsOn(legOf('a')), isEmpty);
    });


    test('with a cryptor that was made and not switched on', () async {
      await key();
      await connect();
      nativeA.failEnable = true;
      await a.setAudioInputDevice('dev');
      await pump(wire, members);
      expect(micsOn(legOf('a')), isEmpty);
      expect(nativeA.made.where((c) => c.sender != null).last.disposed, isTrue);
    });
  });

  for (final at in [0, 2, 4, 6, 8, 12]) {
    test(
      'the key landing during a microphone switch keeps the seal ($at ms)',
      () async {
        await key();
        await connect();
        final switched = a.setAudioInputDevice('dev');
        await Future<void>.delayed(Duration(milliseconds: at));
        await a.setSframeKey(2, Uint8List(32));
        await b.setSframeKey(2, Uint8List(32));
        await switched;
        await pump(wire, members);
        expect(inClear(), isEmpty);
        expectHeard('after both');
      },
    );
  }

  group('a microphone on its way to its cryptor', () {
    late Completer<void> gate;
    setUp(() async {
      await key();
      await connect();
      gate = held();
    });
    void hold() =>
        nativeA.beforeSender = (s) async =>
            s.track?.kind == 'audio' ? await gate.future : null;

    test('is let out by no answer of ours', () async {
      await b.setAudioInputDevice('other');
      final offer = wire.queue.removeAt(
        wire.queue.indexWhere((m) => m.type == 'reneg_offer' && m.to == 'a'),
      );
      hold();
      final switched = a.setAudioInputDevice('dev');
      await Future<void>.delayed(const Duration(milliseconds: 40));
      final answering = a.handleSignal(
        'b',
        offer.type,
        offer.payload,
        'srv',
        'vc',
      );
      await Future<void>.delayed(const Duration(milliseconds: 60));
      expect(inClear(), isEmpty, reason: 'the peer\'s offer let it out');
      gate.complete();
      await switched;
      await answering;
      await pump(wire, members);
      expect(inClear(), isEmpty);
      expectHeard('after the switch');
    });
  });

  test('a leg whose old one still closes gets a cryptor of its own', () async {
    await key();
    await connect();
    final old = legOf('a');
    final gate = held();
    old.beforeClosed = () => gate.future;
    final leaving = a.onPeerLeftMyChannel('b');
    await b.onPeerLeftMyChannel('a');
    await connect();
    expect(identical(legOf('a'), old), isFalse);
    expectHeard('while the old one closes');
    gate.complete();
    await leaving;
    expectHeard('after it closed');
  });

  for (final refuses in [false, true]) {
    test('a leg that will not let go of an unsealed microphone is closed '
        '(${refuses ? 'native says no' : 'it throws'})', () async {
      await key();
      await connect();
      final c = await other('c');
      final toB = built.firstWhere((p) => p.name == 'a#0');
      await a.frameCryptor!.disableSender('b');
      nativeA.failSender = (s) => toB.live.any((t) => t.sender == s);
      toB
        ..removeTrackFails = !refuses
        ..removeTrackRefused = refuses;
      await a.setSframeKey(2, Uint8List(32));
      expect(toB.closed, isTrue);
      expect(c.closed, isFalse);
      expect(micsOn(c).single.sender.track!.enabled, isTrue);
    });
  }

  test('and at once, though the member is the one who dials', () async {
    await key();
    final pc = FakeJsepPc('a-to-0');
    final mic = await navigator.mediaDevices.getUserMedia({
      'audio': true,
      'video': false,
    });
    await pc.addTrack(mic.getAudioTracks().first, mic);
    a.debugAdoptPeer('0', pc);
    unsealable();
    pc.removeTrackFails = true;
    await a.setSframeKey(2, Uint8List(32));
    expect(pc.closed, isTrue);
  });

  group('a leg our microphone is off for want of a cryptor', () {
    late int muted, tries;
    late Map<String, LinkHealth> shown;
    const beat = Duration(milliseconds: 40);
    setUp(() async {
      MicSealTries.spacing = const [beat, beat];
      MicSealTries.rebuildWait = beat * 6;
      muted = tries = 0;
      shown = {};
      a
        ..onMicUnsealed = (() => muted++)
        ..onLinkHealth = (peer, s) => shown[peer] = s.health;
      nativeA.beforeSender = (_) async => tries++;
      await key();
      await connect();
    });
    tearDown(() => MicSealTries.rebuildWait = const Duration(seconds: 20));
    Future<void> beats(int n) => Future<void>.delayed(beat * n);

    test('gets it back by itself, on that leg alone', () async {
      final c = await other('c');
      final toB = built.firstWhere((p) => p.name == 'a#0');
      nativeA.failSender = (s) => toB.live.any((t) => t.sender == s);
      await a.setAudioInputDevice('dev');
      expect(micsOn(toB), isEmpty);
      final now = micsOn(c).single.sender;
      nativeA.failSender = null;
      await beats(3);
      await pump(wire, members, drop: (m) => m.to == 'c');
      expect(micsOn(c).single.sender, same(now));
      final mic = micsOn(toB).single;
      expect(toB.deliversTo(legOf('b'), mic.sender.track!.id!), isTrue);
      expect(nativeA.seals(mic.sender), isTrue);
      expect(muted, 0);
    });

    test(
      'is tried a few times, rebuilt once, then given up: we read as muted',
      () async {
        unsealable();
        final legs = built.length;
        await a.setAudioInputDevice('dev');
        await pump(wire, members);
        await beats(14);
        await pump(wire, members);
        expect(
          built.where((p) => p.name.startsWith('a#')).length,
          2,
          reason: 'one fresh leg',
        );
        expect(built.length, legs + 2);
        expect(muted, 1);
        expect(shown['b'], isNot(LinkHealth.lost));
        final done = tries;
        await b.setAudioInputDevice('other');
        await pump(wire, members);
        await beats(14);
        expect((tries, muted), (done, 1), reason: 'a loop');
      },
    );

    test('given up on is tried again when the person unmutes', () async {
      unsealable();
      await a.setAudioInputDevice('dev');
      await pump(wire, members);
      await beats(14);
      await pump(wire, members);
      expect(muted, 1);
      a.setMuted(true);
      nativeA.failSender = null;
      final done = tries;
      await beats(2);
      expect(tries, done);
      a.setMuted(false);
      await beats(2);
      await pump(wire, members);
      expectHeard('after the unmute');
    });

    test('given up on while others hear us marks that member alone', () async {
      final c = await other('c');
      final legsToB = <FakeJsepPc>{};
      nativeA.failSender = (s) {
        final toB = a.pcFor('b') as FakeJsepPc?;
        if (toB != null) legsToB.add(toB);
        return legsToB.any((p) => p.live.any((t) => t.sender == s));
      };
      await a.setAudioInputDevice('dev');
      await pump(wire, members, drop: (m) => m.to == 'c');
      await beats(14);
      await pump(wire, members, drop: (m) => m.to == 'c');
      expect(muted, 0);
      expect(shown['b'], LinkHealth.lost);
      expect(shown['c'], isNot(LinkHealth.lost));
      expect(micsOn(c), hasLength(1));
      // The transport says it is well: the mark stays, and a push-to-talk
      // press starts no new round.
      final leg = a.pcFor('b')!;
      leg.onConnectionState!(
        RTCPeerConnectionState.RTCPeerConnectionStateConnected,
      );
      expect(shown['b'], LinkHealth.lost);
      final done = tries;
      a.setMuted(true);
      a.setMuted(false);
      await beats(4);
      expect(tries, done);
      // A new microphone is one more try, and its seal clears the mark.
      nativeA.failSender = null;
      await a.setAudioInputDevice('dev-2');
      await pump(wire, members, drop: (m) => m.to == 'c');
      expect(shown['b'], LinkHealth.healthy);
    });

    /// Every leg to b cannot be sealed, the others can.
    void unsealableTowardB() {
      final legs = <FakeJsepPc>{};
      nativeA.failSender = (s) {
        final toB = a.pcFor('b') as FakeJsepPc?;
        if (toB != null) legs.add(toB);
        return legs.any((p) => p.live.any((t) => t.sender == s));
      };
    }

    test('is tried again after a retry whose addTrack failed', () async {
      unsealable();
      await a.setAudioInputDevice('dev');
      nativeA.failSender = null;
      legOf('a').addTrackFails = 1;
      await beats(5);
      await pump(wire, members);
      expectHeard('back');
      expect(muted, 0);
      expect(built, hasLength(2), reason: 'on the leg it had');
    });

    test('is given up on when every retry fails that way', () async {
      unsealable();
      await a.setAudioInputDevice('dev');
      a.pcFactory = (_) async => throw StateError('no connection');
      legOf('a').addTrackFails = 99;
      await beats(5);
      expect(legOf('a').closed, isTrue, reason: 'a fresh leg was tried');
      expect(shown['b'], LinkHealth.lost);
    });

    test('a switch whose addTrack fails brings the new one after all', () async {
      final c = await other('c');
      final toB = built.firstWhere((p) => p.name == 'a#0');
      toB.addTrackFails = 1;
      await a.setAudioInputDevice('dev');
      expect(micsOn(toB), isEmpty, reason: 'control');
      expect(micsOn(c), hasLength(1));
      await beats(3);
      await pump(wire, members, drop: (m) => m.to == 'c');
      final mic = micsOn(toB).single;
      expect(mic.sender.track!.id, micsOn(c).single.sender.track!.id);
      expect(toB.deliversTo(legOf('b'), mic.sender.track!.id!), isTrue);
      expect(nativeA.seals(mic.sender), isTrue);
    });

    test('a native that never answers is given up on', () async {
      final bound = VoiceChannelService.micSwapBound;
      final step = VoiceChannelService.nativeStepBound;
      VoiceChannelService.micSwapBound = beat * 2;
      VoiceChannelService.nativeStepBound = beat * 2;
      MicSealTries.tryWait = beat * 3;
      addTearDown(() {
        VoiceChannelService.micSwapBound = bound;
        VoiceChannelService.nativeStepBound = step;
        MicSealTries.tryWait = const Duration(seconds: 20);
      });
      await other('c');
      final gate = held();
      nativeA.beforeSender = (_) => gate.future;
      unawaited(a.setAudioInputDevice('dev'));
      await beats(26);
      expect(shown['b'], LinkHealth.lost);
    });

    test('a mark goes once that member hears us again', () async {
      await other('c');
      unsealableTowardB();
      await a.setAudioInputDevice('dev');
      await pump(wire, members, drop: (m) => m.to == 'c');
      await beats(14);
      await pump(wire, members, drop: (m) => m.to == 'c');
      expect(shown['b'], LinkHealth.lost, reason: 'control');
      await a.onPeerLeftMyChannel('c');
      nativeA.failSender = null;
      a.setMuted(true);
      a.setMuted(false);
      await beats(4);
      await pump(wire, members);
      expectHeard('after the unmute');
      expect(shown['b'], LinkHealth.healthy);
    });

    test('given up on alone, that member is marked once someone else hears us',
        () async {
      unsealableTowardB();
      await a.setAudioInputDevice('dev');
      await pump(wire, members);
      await beats(14);
      await pump(wire, members);
      expect(muted, 1, reason: 'control');
      expect(shown['b'], isNot(LinkHealth.lost));
      a.setMuted(true);
      await other('c');
      a.setMuted(false);
      await beats(4);
      expect(shown['b'], LinkHealth.lost);
      expect(shown['c'], isNot(LinkHealth.lost));
    });

    test('someone else who hears us says nothing about that member\'s link',
        () async {
      MicSealTries.spacing = const [Duration(minutes: 1)];
      unsealable();
      await a.setAudioInputDevice('dev');
      await pump(wire, members);
      final leg = a.pcFor('b')!;
      for (final state in [
        RTCPeerConnectionState.RTCPeerConnectionStateConnected,
        RTCPeerConnectionState.RTCPeerConnectionStateFailed,
      ]) {
        leg.onConnectionState!(state);
      }
      expect(shown['b'], LinkHealth.reconnecting, reason: 'control');
      nativeA.failSender = null;
      final c = await other('c');
      expect(nativeA.seals(micsOn(c).single.sender), isTrue, reason: 'control');
      expect(shown['b'], LinkHealth.reconnecting);
    });

    test('a mark goes with its leg, and comes back while there is none',
        () async {
      await other('c');
      unsealableTowardB();
      await a.setAudioInputDevice('dev');
      await pump(wire, members, drop: (m) => m.to == 'c');
      await beats(14);
      await pump(wire, members, drop: (m) => m.to == 'c');
      expect(shown['b'], LinkHealth.lost, reason: 'control');
      await a.closePeer('b');
      expect(shown['b'], LinkHealth.healthy, reason: 'control');
      await other('d');
      expect(shown['b'], LinkHealth.lost);
    });

    test('is tried from the start in the next room', () async {
      unsealable();
      await a.setAudioInputDevice('dev');
      await beats(3);
      final before = muted;
      await a.closeAll();
      await a.startAudio('srv', 'vc');
      await a.setSframeKey(1, Uint8List(32));
      unawaited(a.connectToPeer('b').catchError((_) {}));
      await beats(1);
      expect(muted, before, reason: 'the last room counted');
    });

    test('is tried from the start for a member who came back', () async {
      unsealable();
      await a.setAudioInputDevice('dev');
      await beats(3);
      final before = muted;
      await a.onPeerLeftMyChannel('b');
      await b.onPeerLeftMyChannel('a');
      unawaited(a.connectToPeer('b').catchError((_) {}));
      await beats(1);
      expect(muted, before, reason: 'their last stay counted');
    });

    test('is not given up while its fresh leg is still being made', () async {
      unsealable();
      final gate = held();
      final make = a.pcFactory;
      a.pcFactory = (config) async {
        await gate.future;
        return make(config);
      };
      await a.setAudioInputDevice('dev');
      await beats(12);
      expect(legOf('a').closed, isTrue, reason: 'control');
      expect(muted, 0);
      nativeA.failSender = null;
      gate.complete();
      await beats(1);
      await pump(wire, members);
      expect(muted, 0);
      expectHeard('on the fresh leg');
    });

    test('whose retry waits behind a switch gets no second one, and the member '
        'no second offer', () async {
      // Past the first offer's negotiation, within the second switch.
      MicSealTries.spacing = const [Duration(milliseconds: 600)];
      unsealable();
      await a.setAudioInputDevice('dev');
      await pump(wire, members);
      final before = offers('a');
      final done = tries;
      nativeA.failSender = null;
      final gate = held();
      beforeCapture = () => gate.future;
      final switched = a.setAudioInputDevice('dev-2');
      await beats(16);
      expect((tries, built.length), (done, 2), reason: 'control: still waits');
      gate.complete();
      await switched;
      await beats(2);
      expect(micsOn(legOf('a')), hasLength(1));
      await pump(wire, members);
      expect(offers('a') - before, 1);
      expectHeard('after the switch');
    });

    test('goes with the member, and with the room', () async {
      unsealable();
      await a.setAudioInputDevice('dev');
      await a.onPeerLeftMyChannel('b');
      await b.onPeerLeftMyChannel('a');
      final done = tries;
      await beats(12);
      expect((tries, muted), (done, 0));
      unawaited(a.connectToPeer('b').catchError((_) {}));
      await beats(1);
      final again = tries;
      expect(again, greaterThan(done));
      await a.closeAll();
      await beats(12);
      expect((tries, muted), (again, 0));
    });

    test(
      'whose first answer is still out offers it once that landed',
      () async {
        await a.closePeer('b');
        await b.closePeer('a');
        unsealable();
        await a.connectToPeer('b');
        expect(micsOn(legOf('a')), isEmpty);
        nativeA.failSender = null;
        await beats(3);
        expect(micsOn(legOf('a')), hasLength(1));
        await pump(wire, members);
        expectHeard('after the join');
        expect(offers('a'), 1);
      },
    );

    test('is not taken for one the peer stopped', () async {
      MicSealTries.spacing = const [Duration(minutes: 1)];
      unsealable();
      await a.setAudioInputDevice('dev');
      // Its own offer brings the first answer that would look like one.
      final done = (tries, built.length);
      await pump(wire, members);
      await b.setAudioInputDevice('other');
      await pump(wire, members);
      await b.setAudioInputDevice('again');
      await pump(wire, members);
      expect((tries, built.length), done);
    });
  });

  group('a leg that will not let go of the old microphone', () {
    late FakeJsepPc toB, toC;
    late Map<String, LinkHealth> shown;
    setUp(() async {
      await key();
      await connect();
      toC = await other('c');
      toB = built.firstWhere((p) => p.name == 'a#0');
      shown = {};
      a.onLinkHealth = (peer, s) => shown[peer] = s.health;
    });
    MediaStreamTrack micOn(FakeJsepPc leg) => micsOn(leg).single.sender.track!;

    for (final refuses in [true, false]) {
      test('keeps it live (${refuses ? 'native says no' : 'it throws'})',
          () async {
        toB
          ..removeTrackRefused = refuses
          ..removeTrackFails = !refuses;
        await a.setAudioInputDevice('dev');
        await pump(wire, members, drop: (m) => m.to == 'c');
        expect(micOn(toB).id, 'mic-0');
        expect(micOn(toC).id, isNot('mic-0'));
        expect(stoppedTracks, isEmpty);
        expect(inClear(), isEmpty);
        expect(toB.deliversTo(legOf('b'), 'mic-0'), isTrue);
        // It follows the mute like the new one.
        a.setMuted(true);
        expect((micOn(toB).enabled, micOn(toC).enabled), (false, false));
        a.setMuted(false);
        expect((micOn(toB).enabled, micOn(toC).enabled), (true, true));
        // A description of theirs finds no lost section, and adds no second.
        await b.setAudioInputDevice('other');
        await pump(wire, members, drop: (m) => m.to == 'c');
        expect(micOn(toB).id, 'mic-0');
        expect(inClear(), isEmpty);
        // The next switch takes it off, and only then it stops.
        toB
          ..removeTrackRefused = false
          ..removeTrackFails = false;
        await a.setAudioInputDevice('dev-2');
        await pump(wire, members, drop: (m) => m.to == 'c');
        expect(stoppedTracks, contains('mic-0'));
        expect(micOn(toB).id, micOn(toC).id);
        expect(stoppedTracks, isNot(contains(micOn(toB).id)));
        expectHeardOn(toB);
      });
    }

    test('is left alone: no try that would offer it again', () async {
      MicSealTries.spacing = const [Duration(milliseconds: 40)];
      toB.removeTrackRefused = true;
      await a.setAudioInputDevice('dev');
      await Future<void>.delayed(const Duration(milliseconds: 120));
      await pump(wire, members, drop: (m) => m.to == 'c');
      expect(wire.sent.where((m) => m.type == 'reneg_offer' && m.to == 'b'),
          isEmpty);
      expect(micOn(toB).id, 'mic-0');
      expectHeardOn(toB);
    });

    test('so does one that does not say what it carries', () async {
      MicSealTries.spacing = const [Duration(milliseconds: 40)];
      toB.beforeSenders = () => throw StateError('no answer');
      await a.setAudioInputDevice('dev');
      expect(stoppedTracks, isEmpty);
      toB.beforeSenders = null;
      await Future<void>.delayed(const Duration(milliseconds: 80));
      await pump(wire, members, drop: (m) => m.to == 'c');
      expect(micOn(toB).id, 'mic-0');
      expectHeardOn(toB);
    });

    test('until it turns out to carry none: then the new one comes, alone',
        () async {
      MicSealTries.spacing = const [Duration(milliseconds: 40)];
      toB.addTrackFails = 1;
      var asked = 0;
      toB.beforeSenders = () => ++asked == 2 ? throw StateError('late') : null;
      await a.setAudioInputDevice('dev');
      toB.beforeSenders = null;
      await Future<void>.delayed(const Duration(milliseconds: 80));
      await pump(wire, members, drop: (m) => m.to == 'c');
      expect(micOn(toB).id, micOn(toC).id);
      expect(stoppedTracks, ['mic-0']);
      await b.setAudioInputDevice('other');
      await pump(wire, members, drop: (m) => m.to == 'c');
      expect(micOn(toB).id, micOn(toC).id);
      expectHeardOn(toB);
    });

    test('stops it with the leg', () async {
      toB.removeTrackRefused = true;
      await a.setAudioInputDevice('dev');
      expect(stoppedTracks, isEmpty);
      await a.onPeerLeftMyChannel('b');
      expect(stoppedTracks, ['mic-0']);
      expect(micOn(toC).id, isNot('mic-0'));
    });

    test('kept by two legs, it stops with the last one', () async {
      toB.removeTrackRefused = toC.removeTrackRefused = true;
      await a.setAudioInputDevice('dev');
      await a.onPeerLeftMyChannel('b');
      expect(stoppedTracks, isEmpty);
      await a.onPeerLeftMyChannel('c');
      expect(stoppedTracks, ['mic-0']);
    });

    test('stops it when the room is left', () async {
      toB.removeTrackRefused = true;
      await a.setAudioInputDevice('dev');
      await a.closeAll();
      expect(stoppedTracks.toSet(), hasLength(2));
    });
  });

  test('a mute during a microphone switch holds on the legs it has not come '
      'to yet', () async {
    await key();
    await connect();
    final toC = await other('c');
    final toB = built.firstWhere((p) => p.name == 'a#0');
    final gate = held();
    nativeA.beforeSender = (_) => gate.future;
    final switched = a.setAudioInputDevice('dev');
    await Future<void>.delayed(const Duration(milliseconds: 40));
    expect(micsOn(toC).single.sender.track!.id, 'mic-0', reason: 'control');
    a.setMuted(true);
    expect(
      [for (final leg in [toB, toC]) micsOn(leg).single.sender.track!.enabled],
      [false, false],
    );
    gate.complete();
    await switched;
    expect(
      [for (final leg in [toB, toC]) micsOn(leg).single.sender.track!.enabled],
      [false, false],
    );
  });

  group('a microphone whose offer', () {
    setUp(() async {
      await key();
      await connect();
    });
    bool heardFrom(String who, String by) {
      final mic = micsOn(legOf(who)).single;
      return legOf(who).deliversTo(legOf(by), mic.sender.track!.id!);
    }

    test('lost a glare is offered again', () async {
      await b.setAudioInputDevice('dev-b');
      await a.startCamera();
      await pump(wire, members);
      expect(heardFrom('b', 'a'), isTrue);
      expect(heardFrom('a', 'b'), isTrue);
      expect((offers('a'), offers('b')), (1, 2), reason: 'and only once');
    });

    test('won one is not', () async {
      await a.setAudioInputDevice('dev-a');
      await b.startCamera();
      await pump(wire, members);
      expect(heardFrom('a', 'b'), isTrue);
      expect(offers('a'), 1);
    });
  });

  group('an offer that lands while our microphone is being sealed', () {
    const beat = Duration(milliseconds: 40);
    late Duration step, swap;
    setUp(() async {
      step = VoiceChannelService.nativeStepBound;
      swap = VoiceChannelService.micSwapBound;
      await key();
      await connect();
    });
    tearDown(() {
      VoiceChannelService.nativeStepBound = step;
      VoiceChannelService.micSwapBound = swap;
    });

    // Either end may be the one that wins a glare.
    for (final (slow, other) in [('a', 'b'), ('b', 'a')]) {
      Future<(Completer<void>, Future<void>, Future<Object?>)> begin() async {
        final gate = held();
        (slow == 'a' ? nativeA : nativeB).beforeSender = (_) => gate.future;
        await members[other]!.setAudioInputDevice('other');
        final offer = wire.queue.removeAt(
          wire.queue.indexWhere((m) => m.type == 'reneg_offer' && m.to == slow),
        );
        final switched = members[slow]!.setAudioInputDevice('dev');
        await Future<void>.delayed(beat);
        final answered = members[slow]!
            .handleSignal(other, offer.type, offer.payload, 'srv', 'vc')
            .then<Object?>((_) => null, onError: (Object e) => e);
        return (gate, switched, answered);
      }

      Future<void> bothHeard() async {
        await pump(wire, members);
        for (final (from, to) in [(slow, other), (other, slow)]) {
          final mic = micsOn(legOf(from)).single;
          expect(
            legOf(from).deliversTo(legOf(to), mic.sender.track!.id!),
            isTrue,
            reason: '$from to $to',
          );
        }
      }

      test('is answered once it is, however slow ($slow is)', () async {
        VoiceChannelService.nativeStepBound = beat * 3;
        final (gate, switched, answered) = await begin();
        await Future<void>.delayed(beat * 8);
        expect(inClear(), isEmpty);
        gate.complete();
        await switched;
        expect(await answered, isNull);
        await bothHeard();
        expect(built, hasLength(2), reason: 'on the same connections');
      });

      test('and when it never is, the leg is rebuilt ($slow is)', () async {
        VoiceChannelService.micSwapBound = beat * 3;
        final (gate, switched, answered) = await begin();
        expect(await answered, isA<TimeoutException>());
        gate.complete();
        await switched;
        await bothHeard();
        expect(legOf('a').name, isNot('a#0'), reason: 'a fresh leg');
      });
    }
  });

  test('a cryptor made before the key that will not move to it is not kept',
      () async {
    MicSealTries.spacing = const [Duration(milliseconds: 40)];
    await a.connectToPeer('b');
    final tx = nativeA.made.singleWhere((c) => c.sender != null)..stuck = true;
    await key(5);
    await Future<void>.delayed(const Duration(milliseconds: 80));
    await pump(wire, members);
    expectHeard('with the key');
    final now = nativeA.made.lastWhere((c) => c.sender != null && !c.disposed);
    expect((now.slot, tx.disposed), (5, true));
  });

  test('a cryptor that will not move to the room\'s new key is not kept: the '
      'microphone comes back on a fresh one', () async {
    MicSealTries.spacing = const [Duration(milliseconds: 40)];
    await key();
    await connect();
    final tx = nativeA.made.singleWhere((c) => c.sender != null);
    tx.stuck = true;
    expect(await clearDuring(() => key(5)), isEmpty);
    await Future<void>.delayed(const Duration(milliseconds: 80));
    await pump(wire, members);
    expectHeard('with the new key');
    final now = nativeA.made.lastWhere((c) => c.sender != null && !c.disposed);
    expect((now.slot, tx.disposed), (5, true));
  });

  test('an old microphone that does not come off keeps its cryptor', () async {
    await key();
    await connect();
    legOf('a').removeTrackFails = true;
    final sender = micsOn(legOf('a')).single.sender;
    await a.setAudioInputDevice('dev');
    legOf('a').removeTrackFails = false;
    expect(micsOn(legOf('a')).single.sender, same(sender));
    expect(nativeA.seals(sender), isTrue);
  });
}
