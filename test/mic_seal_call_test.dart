import 'dart:async';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/mic_seal.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// Our microphone in a 1:1 call is sealed by SFrame or carries no sound
/// (HOL-SEC-332): on every path that puts it on a sender, and before the key.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: WireApi()));

  late FakeJsepPc pa, pb;
  late VoiceService sa, sb;
  late FakeFrameCryptorFactory nativeA, nativeB;
  late int resent;

  Iterable<FakeJsepTransceiver> mics(FakeJsepPc pc) =>
      pc.live.where((t) => t.kind == 'audio' && t.sender.track != null);
  bool sends(FakeJsepTransceiver t) =>
      t.current == TransceiverDirection.SendRecv ||
      t.current == TransceiverDirection.SendOnly;

  VoiceService service(
    String id,
    FakeFrameCryptorFactory native,
    void Function(FakeJsepPc) built,
  ) => VoiceService(localPeerId: id, iceServers: const {})
    ..debugCryptorFactory = native
    ..pcFactory = (_) async {
      final pc = FakeJsepPc(id);
      built(pc);
      return pc;
    };

  // Released first in tearDown: a teardown waits for what a failed test holds.
  final gates = <Completer<void>>[];
  Completer<void> held() {
    final gate = Completer<void>();
    gates.add(gate);
    return gate;
  }

  setUp(() {
    // Long: only the group about them waits for a retry.
    MicSealTries.spacing = const [Duration(minutes: 1)];
    FakeJsepPc.modelReceivers = true;
    mockNativeMic();
    nativeA = FakeFrameCryptorFactory();
    nativeB = FakeFrameCryptorFactory();
    resent = 0;
    sa = service('a', nativeA, (pc) => pa = pc)..onMicResent = () => resent++;
    sb = service('b', nativeB, (pc) => pb = pc);
  });

  tearDown(() async {
    for (final gate in gates) {
      if (!gate.isCompleted) gate.complete();
    }
    gates.clear();
    await sa.endCall();
    await sb.endCall();
    FakeJsepPc.modelReceivers = false;
  });

  /// A call as the provider sets one up; [keyed] as every call since 0.3.1:
  /// each end has the key on before its description leaves.
  Future<void> connect({bool keyed = true}) async {
    final offer = await sa.createOffer('b', 'c1');
    if (keyed) await sa.setSframeKey('b', Uint8List(32));
    final answer = await sb.handleOffer('a', 'c1', offer);
    if (keyed) await sb.setSframeKey('a', Uint8List(32));
    await sa.handleAnswer(answer);
    await Future<void>.delayed(const Duration(milliseconds: 40));
  }

  Future<void> renegotiate(VoiceService from, VoiceService to) async {
    final offer = await from.createRenegotiationOffer();
    final answer = await to.handleRenegotiationOffer(offer!);
    await from.handleAnswer(answer!);
    await Future<void>.delayed(const Duration(milliseconds: 60));
  }

  void unsealable() => nativeA.failSender = (s) => s.track?.kind == 'audio';

  /// Microphones of a's native may send now with no cryptor on them.
  List<String> inClear() => [
    for (final t in mics(pa))
      if (sends(t) &&
          t.sender.track!.enabled &&
          !pa.closed &&
          !nativeA.seals(t.sender))
        t.sender.track!.id!,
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
    final mic = mics(pa).where((t) => !t.stopping).single;
    expect(pa.deliversTo(pb, mic.sender.track!.id!), isTrue, reason: when);
    expect(mic.sender.track!.enabled, isTrue, reason: when);
    expect(nativeA.seals(mic.sender), isTrue, reason: 'sealed, $when');
  }

  Future<void> loseSection() async {
    for (final t in pa.live.where((t) => t.kind == 'audio')) {
      t.stopping = true;
    }
    await renegotiate(sb, sa);
  }

  test('a normal call is heard from its first negotiation, sealed', () async {
    expect(await clearDuring(connect), isEmpty);
    expectHeard('at the start');
    expect(pa.remoteApplied, 1);
    expect(resent, 0, reason: 'nothing to negotiate again');
    expect(nativeA.made.where((c) => c.sender != null), hasLength(1));
    expect(nativeA.keys.slots.keys, [0]);
    expect(nativeA.made.firstWhere((c) => c.sender != null).slot, 0);
  });

  test('before there is a key nothing goes out in clear, and the key alone '
      'opens the voice', () async {
    expect(await clearDuring(() => connect(keyed: false)), isEmpty);
    final sender = mics(pa).single.sender;
    await sa.setSframeKey('b', Uint8List(32));
    await sb.setSframeKey('a', Uint8List(32));
    expectHeard('with the key');
    expect(mics(pa).single.sender, same(sender));
    expect(nativeA.made.where((c) => c.sender != null), hasLength(1));
    expect(resent, 0);
  });

  test('with no key there is no cryptor failure to heal', () async {
    var pings = 0;
    sa.onSframeHealNeeded = () => pings++;
    await connect(keyed: false);
    final tx = nativeA.made.where((c) => c.sender != null).firstOrNull;
    tx?.onFrameCryptorStateChanged!(
      tx.participantId,
      FrameCryptorState.FrameCryptorStateMissingKey,
    );
    await pumpEventQueue();
    expect(pings, 0);
    await sa.setSframeKey('b', Uint8List(32));
    tx?.onFrameCryptorStateChanged!(
      tx.participantId,
      FrameCryptorState.FrameCryptorStateMissingKey,
    );
    await pumpEventQueue();
    expect(pings, 1, reason: 'with a key it is one');
  });

  group('a microphone that cannot be sealed is on no sender:', () {
    for (final caller in [true, false]) {
      test('as we ${caller ? 'call' : 'answer'}', () async {
        unsealable();
        nativeB.failSender = nativeA.failSender;
        expect(await clearDuring(connect), isEmpty);
        expect(mics(caller ? pa : pb), isEmpty);
        expect(
          (caller ? pa : pb).hearsPeer || pa.live.isNotEmpty,
          isTrue,
          reason: 'the call is still up, to listen',
        );
      });
    }

    test('one nobody sealed, as the key lands', () async {
      await connect(keyed: false);
      await sa.frameCryptor?.disableSender('b');
      unsealable();
      await sa.setSframeKey('b', Uint8List(32));
      expect(mics(pa), isEmpty);
    });

    test('after a microphone switch', () async {
      await connect();
      unsealable();
      expect(
        await clearDuring(() async {
          expect(
            await sa.setAudioInputDevice('dev'),
            isTrue,
            reason: 'the peer must hear that the old one is gone',
          );
          await renegotiate(sa, sb);
        }),
        isEmpty,
      );
      expect(mics(pa), isEmpty);
    });

    test('after its section was lost', () async {
      await connect();
      unsealable();
      expect(await clearDuring(loseSection), isEmpty);
      expect(mics(pa).where((t) => !t.stopping), isEmpty);
    });

    test('with a cryptor that was made and not switched on', () async {
      await connect();
      nativeA.failEnable = true;
      await sa.setAudioInputDevice('dev');
      await renegotiate(sa, sb);
      expect(mics(pa), isEmpty);
      expect(nativeA.made.where((c) => c.sender != null).last.disposed, isTrue);
    });
  });

  group('an ICE restart, which keeps the sender and its cryptor,', () {
    test('is not heard: one cryptor, and the track stays as it is', () async {
      await connect();
      final mic = mics(pa).single;
      final was = nativeA.made.where((c) => c.sender != null).single;
      var off = false;
      final watch = Timer.periodic(
        const Duration(milliseconds: 1),
        (_) => off |= !mic.sender.track!.enabled || !nativeA.seals(mic.sender),
      );
      expect(await clearDuring(sa.healSframeAfterTransportRebuild), isEmpty);
      watch.cancel();
      expect(off, isFalse, reason: 'our voice was cut');
      expect(nativeA.made.where((c) => c.sender != null).single, same(was));
      expect(nativeA.calls, isNot(contains('${was.name}.setEnabled:false')));
      expect(
        nativeA.made.where((c) => c.receiver != null && !c.disposed),
        hasLength(1),
      );
      expect(
        nativeA.made.where((c) => c.receiver != null).length,
        greaterThan(1),
        reason: 'the decryptor is made again',
      );
      expectHeard('after the restart');
    });

    test('and native that makes no cryptor any more changes nothing', () async {
      await connect();
      unsealable();
      nativeA.beforeSender = (_) => held().future;
      await sa.healSframeAfterTransportRebuild();
      sa.setMuted(true);
      sa.setMuted(false);
      expectHeard('after the restart');
    });

    test('a muted one stays muted', () async {
      await connect();
      sa.setMuted(true);
      await sa.healSframeAfterTransportRebuild();
      expect(mics(pa).single.sender.track!.enabled, isFalse);
      sa.setMuted(false);
      expectHeard('unmuted');
    });

    // The switch begins this many ms into the restart.
    for (final at in [0, 2, 4, 6, 8, 12]) {
      test('a microphone switch meanwhile stays sealed ($at ms)', () async {
        await connect();
        final heal = sa.healSframeAfterTransportRebuild();
        await Future<void>.delayed(Duration(milliseconds: at));
        await sa.setAudioInputDevice('dev');
        await heal;
        await Future<void>.delayed(const Duration(milliseconds: 40));
        await renegotiate(sa, sb);
        expect(inClear(), isEmpty);
        expectHeard('after both');
      });

      test(
        'a restart during a microphone switch stays sealed ($at ms)',
        () async {
          await connect();
          final switched = sa.setAudioInputDevice('dev');
          await Future<void>.delayed(Duration(milliseconds: at));
          await sa.healSframeAfterTransportRebuild();
          await switched;
          await Future<void>.delayed(const Duration(milliseconds: 40));
          await renegotiate(sa, sb);
          expect(inClear(), isEmpty);
          expectHeard('after both');
        },
      );

      test(
        'the key put on again during a switch stays sealed ($at ms)',
        () async {
          await connect();
          final switched = sa.setAudioInputDevice('dev');
          await Future<void>.delayed(Duration(milliseconds: at));
          await sa.setSframeKey('b', Uint8List(32));
          await switched;
          await renegotiate(sa, sb);
          expect(inClear(), isEmpty);
          expectHeard('after both');
        },
      );
    }
  });

  group('a microphone on its way to its cryptor', () {
    late Completer<void> gate;
    Future<void> switching() async {
      await connect();
      // The peer retired a section of its own: our next sender may take it.
      await sb.setAudioInputDevice('other');
      gate = held();
      nativeA.beforeSender = (s) async =>
          s.track?.kind == 'audio' ? await gate.future : null;
    }

    test('is let out by no answer of ours', () async {
      await switching();
      final offer = await sb.createRenegotiationOffer();
      final switched = sa.setAudioInputDevice('dev');
      await Future<void>.delayed(const Duration(milliseconds: 40));
      final answering = sa.handleRenegotiationOffer(offer!);
      await Future<void>.delayed(const Duration(milliseconds: 60));
      expect(inClear(), isEmpty, reason: 'the peer\'s offer let it out');
      gate.complete();
      expect(await switched, isTrue);
      await sb.handleAnswer((await answering)!);
      await renegotiate(sa, sb);
      expect(inClear(), isEmpty);
      expectHeard('after the switch');
    });

    test('is in no offer of ours', () async {
      await switching();
      final switched = sa.setAudioInputDevice('dev');
      await Future<void>.delayed(const Duration(milliseconds: 40));
      var offered = false;
      final offering = sa.createRenegotiationOffer().then(
        (_) => offered = true,
      );
      await Future<void>.delayed(const Duration(milliseconds: 60));
      expect(offered, isFalse);
      gate.complete();
      await switched;
      await offering;
    });
  });

  for (final refuses in [false, true]) {
    test('a microphone that will not come off its sender is silenced '
        '(${refuses ? 'native says no' : 'it throws'})', () async {
      await connect();
      await sa.frameCryptor!.disableSender('b');
      unsealable();
      pa
        ..removeTrackRefused = refuses
        ..removeTrackFails = !refuses;
      await sa.setSframeKey('b', Uint8List(32));
      expect(inClear(), isEmpty);
      expect(mics(pa).single.sender.track!.enabled, isFalse);
      sa.setMuted(true);
      sa.setMuted(false);
      expect(inClear(), isEmpty, reason: 'an unmute let it out');
      // It lets go for the next microphone.
      pa
        ..removeTrackRefused = false
        ..removeTrackFails = false;
      nativeA.failSender = null;
      expect(await sa.setAudioInputDevice('dev'), isTrue);
      await renegotiate(sa, sb);
      expectHeard('the next one');
    });
  }

  test('nor does one that never got a cryptor send a sound', () async {
    await connect();
    await sa.frameCryptor!.disableSender('b');
    unsealable();
    pa.removeTrackFails = true;
    await sa.setSframeKey('b', Uint8List(32));
    expect(inClear(), isEmpty);
    pa.removeTrackFails = false;
  });

  test('nor a new one that will not come off again', () async {
    await connect();
    unsealable();
    // The old one still came off.
    nativeA.beforeSender = (_) async => pa.removeTrackFails = true;
    expect(await sa.setAudioInputDevice('dev'), isTrue);
    await renegotiate(sa, sb);
    expect(inClear(), isEmpty);
    sa.setMuted(true);
    sa.setMuted(false);
    expect(inClear(), isEmpty, reason: 'an unmute let it out');
    pa.removeTrackFails = false;
  });

  test('a call that ends while its keys are being made keeps none', () async {
    final slow = _SlowKeys(held());
    sa.debugCryptorFactory = slow;
    final offering = sa
        .createOffer('b', 'c1')
        .then<Object?>((s) => s, onError: (Object e) => e);
    await Future<void>.delayed(const Duration(milliseconds: 60));
    expect(slow.asked, isTrue);
    await sa.endCall();
    slow.gate.complete();
    expect(await offering, isA<MediaSuperseded>());
    expect(slow.keys.disposed, isTrue);
  });

  group('a microphone that is off for want of a cryptor', () {
    late int rebuilds, givenUp, tries;
    const beat = Duration(milliseconds: 30);
    setUp(() {
      MicSealTries.spacing = const [beat, beat];
      MicSealTries.rebuildWait = beat * 4;
      rebuilds = givenUp = tries = 0;
      sa
        ..onMediaRebuildWanted = (() => rebuilds++)
        ..onMicUnsealed = () => givenUp++;
      nativeA.beforeSender = (_) async => tries++;
    });
    tearDown(() => MicSealTries.rebuildWait = const Duration(seconds: 20));
    Future<void> beats(int n) => Future<void>.delayed(beat * n);

    /// For what the tries bring about: a busy machine gets there later.
    Future<void> until(bool Function() there) async {
      for (var i = 0; i < 100 && !there(); i++) {
        await Future<void>.delayed(const Duration(milliseconds: 5));
      }
    }

    /// A microphone switch whose seal fails: the call has none now.
    Future<void> loseSeal() async {
      await sa.setAudioInputDevice('unsealed');
      expect(mics(pa), isEmpty, reason: 'control');
    }

    test('comes back by itself on a fresh sender', () async {
      await connect();
      unsealable();
      await sa.setAudioInputDevice('dev');
      expect(mics(pa), isEmpty);
      nativeA.failSender = null;
      expect(await clearDuring(() => beats(3)), isEmpty);
      expect(resent, 1, reason: 'the call owner offers it');
      await renegotiate(sa, sb);
      expectHeard('back');
      expect((rebuilds, givenUp), (0, 0));
      await beats(8);
      expect(resent, 1);
    });

    test('once back is as good as new: a lost section is healed, and a later '
        'failure gets every try', () async {
      await connect();
      unsealable();
      await sa.setAudioInputDevice('dev');
      nativeA.failSender = null;
      await beats(3);
      await renegotiate(sa, sb);
      await loseSection();
      await renegotiate(sa, sb);
      expectHeard('after the heal');
      unsealable();
      await sa.setAudioInputDevice('dev-2');
      tries = 0;
      await beats(4);
      expect((tries, rebuilds), (2, 1));
    });

    test('comes back in a call that began without it', () async {
      MicSealTries.spacing = const [Duration(milliseconds: 300)];
      unsealable();
      await connect();
      expect(mics(pa), isEmpty);
      nativeA.failSender = null;
      await beats(12);
      expect(resent, 1);
      await renegotiate(sa, sb);
      expectHeard('back');
    });

    test(
      'is tried a few times, then on a fresh connection, then given up',
      () async {
        await connect();
        unsealable();
        tries = 0;
        await loseSeal();
        await until(() => rebuilds == 1);
        expect((tries, rebuilds, givenUp), (3, 1, 0));
        await beats(12);
        expect((tries, rebuilds, givenUp), (3, 1, 1));
        // Nothing the peer sends starts another round.
        for (var i = 0; i < 3; i++) {
          await renegotiate(sb, sa);
          await beats(2);
        }
        expect((tries, rebuilds, givenUp), (3, 1, 1));
        expect(mics(pa), isEmpty);
      },
    );

    test(
      'is given up at once when the fresh connection cannot seal it either',
      () async {
        await connect();
        unsealable();
        sa.onMediaRebuildWanted = () => rebuilds++;
        await loseSeal();
        await until(() => rebuilds == 1);
        expect(rebuilds, 1);
        await sb.endForRebuild('c1');
        await connect();
        expect(givenUp, 1);
        await beats(8);
        expect((rebuilds, givenUp), (1, 1));
      },
    );

    test('is heard again when the fresh connection seals it', () async {
      await connect();
      unsealable();
      await loseSeal();
      await until(() => rebuilds == 1);
      nativeA.failSender = null;
      await sb.endForRebuild('c1');
      await connect();
      expectHeard('after the rebuild');
      await beats(8);
      expect((rebuilds, givenUp), (1, 0));
    });

    test('is tried again when the person unmutes', () async {
      await connect();
      unsealable();
      await loseSeal();
      await beats(14);
      expect(givenUp, 1);
      sa.setMuted(true);
      await beats(4);
      nativeA.failSender = null;
      final before = tries;
      await beats(2);
      expect(tries, before, reason: 'muted: nobody asked');
      sa.setMuted(false);
      await beats(2);
      expect(resent, 1);
      await renegotiate(sa, sb);
      expectHeard('unmuted');
    });

    test('is given up again when that fails too', () async {
      await connect();
      unsealable();
      await loseSeal();
      await beats(14);
      sa.setMuted(true);
      sa.setMuted(false);
      await beats(14);
      expect((rebuilds, givenUp), (2, 2));
    });

    test('an unmute with a sealed microphone tries nothing', () async {
      await connect();
      tries = 0;
      sa.setMuted(true);
      sa.setMuted(false);
      await beats(2);
      expect(tries, 0);
    });

    test('a call that ended is asked for nothing', () async {
      await connect();
      unsealable();
      await loseSeal();
      await sa.endCall();
      tries = 0;
      await beats(12);
      expect((tries, rebuilds, givenUp), (0, 0, 0));
      // The next call starts with every try.
      await connect();
      await beats(4);
      expect((tries, rebuilds), (3, 1));
    });

    test('a new microphone takes its place while it waits', () async {
      await connect();
      unsealable();
      await loseSeal();
      nativeA.failSender = null;
      await sa.setAudioInputDevice('dev');
      await beats(10);
      await renegotiate(sa, sb);
      expect(mics(pa), hasLength(1));
      expect((resent, rebuilds, givenUp), (0, 0, 0));
      expectHeard('the new one');
    });

    test(
      'a retry behind a switch that sealed the new one adds no second',
      () async {
        await connect();
        unsealable();
        await loseSeal();
        nativeA.failSender = null;
        final gate = held();
        beforeCapture = () => gate.future;
        final switched = sa.setAudioInputDevice('dev');
        await beats(2);
        gate.complete();
        expect(await switched, isTrue);
        await beats(2);
        expect(mics(pa), hasLength(1));
        expect(resent, 0);
      },
    );

    test(
      'is not given up while the fresh connection is still being made',
      () async {
        await connect();
        unsealable();
        await loseSeal();
        await until(() => rebuilds == 1);
        expect(rebuilds, 1);
        nativeA.failSender = null;
        final gate = held();
        beforeCapture = () => gate.future;
        final offering = sa.createOffer('b', 'c1');
        await beats(8);
        gate.complete();
        await offering;
        expect(givenUp, 0);
        expect(mics(pa), hasLength(1));
      },
    );

    test('is tried again after a retry whose addTrack failed', () async {
      await connect();
      unsealable();
      await loseSeal();
      nativeA.failSender = null;
      pa.addTrackFails = 1;
      await beats(6);
      expect(resent, 1);
      await renegotiate(sa, sb);
      expectHeard('back');
      expect((rebuilds, givenUp), (0, 0));
    });

    test('is given up on when every retry fails that way', () async {
      await connect();
      unsealable();
      await loseSeal();
      nativeA.failSender = null;
      pa.addTrackFails = 99;
      await beats(14);
      expect((rebuilds, givenUp), (1, 1));
    });

    test('nor does a lost section stay unhealed after such a retry', () async {
      await connect();
      unsealable();
      await loseSeal();
      nativeA.failSender = null;
      pa.addTrackFails = 1;
      await beats(6);
      await renegotiate(sa, sb);
      await loseSection();
      await renegotiate(sa, sb);
      expectHeard('after the heal');
    });

    test('a switch that lost the old one and could not add the new one brings '
        'the old one back', () async {
      await connect();
      pa.addTrackFails = 1;
      expect(await sa.setAudioInputDevice('dev'), isFalse);
      expect(mics(pa), isEmpty, reason: 'control');
      await beats(4);
      expect(resent, 1);
      await renegotiate(sa, sb);
      expectHeard('the old one');
      expect(stoppedTracks, ['mic-2'], reason: 'the new one was let go');
    });

    test('a switch that native refuses every step of is given up on', () async {
      await connect();
      pa.addTrackFails = 99;
      await sa.setAudioInputDevice('dev');
      await beats(14);
      expect((rebuilds, givenUp), (1, 1));
    });

    test('a switch the old one stays through starts no tries', () async {
      await connect();
      pa.removeTrackRefused = true;
      expect(await sa.setAudioInputDevice('dev'), isFalse);
      pa.removeTrackRefused = false;
      tries = 0;
      await beats(14);
      expect((tries, resent, rebuilds, givenUp), (0, 0, 0, 0));
      expectHeard('on the old one');
    });

    test('a switch that cannot say what stayed finds the old one there, and '
        'adds no second', () async {
      await connect();
      pa.beforeSenders = () => throw StateError('no answer');
      expect(await sa.setAudioInputDevice('dev'), isFalse);
      pa.beforeSenders = null;
      await until(() => resent == 1);
      expect(resent, 1, reason: 'control: it was tried again');
      expect(mics(pa), hasLength(1));
      await renegotiate(sa, sb);
      expectHeard('on the old one');
    });

    group('and a native that never answers', () {
      late Duration bound;
      setUp(() {
        bound = VoiceService.micSwapBound;
        VoiceService.micSwapBound = beat * 2;
        MicSealTries.tryWait = beat * 3;
      });
      tearDown(() {
        VoiceService.micSwapBound = bound;
        MicSealTries.tryWait = const Duration(seconds: 20);
      });

      test('is given up on, in a switch', () async {
        await connect();
        final gate = held();
        nativeA.beforeSender = (_) => gate.future;
        unawaited(sa.setAudioInputDevice('dev'));
        await beats(26);
        expect((rebuilds, givenUp), (1, 1));
      });

      test('is given up on, in a retry', () async {
        await connect();
        unsealable();
        await loseSeal();
        final gate = held();
        nativeA.beforeSender = (_) => gate.future;
        await beats(26);
        expect((rebuilds, givenUp), (1, 1));
      });

      test('but one that answers late is heard, once', () async {
        await connect();
        final gate = held();
        nativeA.beforeSender = (_) => gate.future;
        final switched = sa.setAudioInputDevice('dev');
        await beats(4);
        gate.complete();
        await switched;
        await beats(8);
        await renegotiate(sa, sb);
        expectHeard('late');
        expect(givenUp, 0);
      });

      test('holds nothing over the next call', () async {
        await connect();
        final gate = held();
        nativeA.beforeSender = (_) => gate.future;
        unawaited(sa.setAudioInputDevice('dev'));
        await beats(1);
        nativeA.beforeSender = null;
        await sa.endCall();
        await sb.endCall();
        await connect();
        sa.setMuted(true);
        sa.setMuted(false);
        expectHeard('in the next call');
        await beats(26);
        expect((rebuilds, givenUp), (0, 0));
      });
    });

    test('one that will not come off its sender gets no second one', () async {
      await connect();
      unsealable();
      pa.removeTrackFails = true;
      await sa.frameCryptor!.disableSender('b');
      await sa.setSframeKey('b', Uint8List(32));
      nativeA.failSender = null;
      await beats(3);
      expect(mics(pa), hasLength(1));
      expect(rebuilds, 1);
      expect(inClear(), isEmpty);
      final stuck = pa..removeTrackFails = false;
      await sb.endForRebuild('c1');
      await connect();
      expect(pa, isNot(same(stuck)));
      expectHeard('on the fresh connection');
      sa.setMuted(true);
      sa.setMuted(false);
      expectHeard('after an unmute there');
    });
  });

  for (final at in [0, 2, 4, 6]) {
    test(
      'a mute that lands during a switch holds for the new one ($at ms)',
      () async {
        await connect();
        final switched = sa.setAudioInputDevice('dev');
        await Future<void>.delayed(Duration(milliseconds: at));
        sa.setMuted(true);
        expect(await switched, isTrue);
        expect(mics(pa).single.sender.track!.enabled, isFalse);
      },
    );
  }

  test('an old microphone that does not come off keeps its cryptor', () async {
    await connect();
    pa.removeTrackFails = true;
    expect(await sa.setAudioInputDevice('dev'), isFalse);
    pa.removeTrackFails = false;
    expect(inClear(), isEmpty);
    expectHeard('on the old one');
  });

  test(
    'a call whose cryptors native refuses altogether is up, unheard',
    () async {
      final broken = _NoKeys();
      sa.debugCryptorFactory = broken;
      final offer = await sa.createOffer('b', 'c1');
      expect(mics(pa), isEmpty);
      expect(offer, contains('m=audio'));
      // The next try makes them afresh.
      broken.works = true;
      await sa.setSframeKey('b', Uint8List(32));
      await sa.setAudioInputDevice('dev');
      expect(mics(pa), hasLength(1));
      expect(broken.seals(mics(pa).single.sender), isTrue);
    },
  );
}

class _NoKeys extends FakeFrameCryptorFactory {
  bool works = false;

  @override
  Future<KeyProvider> createDefaultKeyProvider(KeyProviderOptions options) =>
      works
      ? super.createDefaultKeyProvider(options)
      : throw StateError('no key provider');
}

class _SlowKeys extends FakeFrameCryptorFactory {
  _SlowKeys(this.gate);
  final Completer<void> gate;
  bool asked = false;

  @override
  Future<KeyProvider> createDefaultKeyProvider(
    KeyProviderOptions options,
  ) async {
    asked = true;
    await gate.future;
    return super.createDefaultKeyProvider(options);
  }
}
