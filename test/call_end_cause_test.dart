import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/call_record.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/lost_call_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/voice_level_provider.dart';
import 'package:hollow/src/core/services/audio_route.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/api/storage.dart' show CallRecord;
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/test_app.dart';

/// #154: why the last DM call ended, as the OS call mirror reads it once the
/// call is idle (`end` reason local / remote / failed). Set once per call by
/// its first teardown, a teardown with no cause reads as a lost link (as the
/// call record does), and a new call starts with none.
///
/// Drives the real `CallNotifier`.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const webrtcMethod = MethodChannel('FlutterWebRTC.Method');

  setUpAll(() {
    RustLib.initMock(api: _Api());
    SoundService.enabled = false;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('FlutterWebRTC.Event'), (_) async => null);
  });

  setUp(() {
    CallNotifier.debugMobileOverride = true;
    VoiceChannelNotifier.debugMobileOverride = true;
    AudioRoutes.debugSupportedOverride = true;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtcMethod, (call) async {
      if (call.method == 'getSources') return {'sources': const []};
      return null;
    });
  });

  tearDown(() {
    CallNotifier.debugMobileOverride = null;
    VoiceChannelNotifier.debugMobileOverride = null;
    AudioRoutes.debugSupportedOverride = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtcMethod, null);
  });

  // Not disposed: the failed fake offer leaves a teardown that outlives the
  // test and would read a disposed container.
  ProviderContainer container() => ProviderContainer(
      overrides: hollowTestOverrides(extra: [
        voiceChannelProvider.overrideWith(_NotInRoom.new),
      ]));

  test('a call torn down with no cause reads as a lost link', () async {
    final c = container();
    final call = c.read(callProvider.notifier);
    await call.startCall('peer');
    // Gone before it connected: the teardown names no cause.
    await call.handlePeerDisconnected('peer');
    expect(c.read(callProvider).status, CallStatus.idle);
    expect(call.lastEndCause, CallEndCause.linkLost);
  });

  test('a new call starts with no end cause of its own', () async {
    final c = container();
    final call = c.read(callProvider.notifier);
    await call.startCall('peer');
    final callId = c.read(callProvider).callId!;
    await call.handleCallSignal('peer', 'end', callId);
    expect(call.lastEndCause, CallEndCause.remoteEnd);
    await call.startCall('peer');
    expect(c.read(callProvider).status, CallStatus.ringing);
    expect(call.lastEndCause, isNull,
        reason: 'the last call\'s end belongs to the last call');
  });

  test('an incoming call starts with no end cause of its own', () async {
    final c = container();
    final call = c.read(callProvider.notifier);
    await call.startCall('peer');
    final callId = c.read(callProvider).callId!;
    await call.handleCallSignal('peer', 'end', callId);
    expect(call.lastEndCause, CallEndCause.remoteEnd);
    await call.handleCallSignal('peer', 'invite', '{"call_id":"c2"}');
    expect(c.read(callProvider).status, CallStatus.ringing);
    expect(call.lastEndCause, isNull);
  });

  // Both sides hanging up at once: the peer's `end` (or a busy, a reject, the
  // link giving out) lands while our own hang-up is still tearing down. The
  // first end owns the teardown and its cause; a second one changes nothing.
  group('an end crossing a teardown already under way', () {
    setUp(_Api.records.clear);

    ({ProviderContainer c, CallNotifier call, _FakeVoice voice, _Levels levels})
        rig({CallState? live, bool lapsing = false}) {
      final voice = _FakeVoice();
      final levels = _Levels();
      final c = ProviderContainer(
          overrides: hollowTestOverrides(extra: [
        voiceChannelProvider.overrideWith(_NotInRoom.new),
        callLevelProvider.overrideWith(() => levels),
        callProvider.overrideWith(() => _Call(voice, live, lapsing: lapsing)),
      ]));
      addTearDown(c.dispose);
      return (
        c: c,
        call: c.read(callProvider.notifier),
        voice: voice,
        levels: levels
      );
    }

    test('their end during our hang-up keeps our hang-up and its line',
        () async {
      final r = rig();
      await r.call.startCall('peer');
      final callId = r.c.read(callProvider).callId!;
      final gate = r.voice.gate = Completer<void>();

      final ours = r.call.endCall();
      await Future<void>.delayed(Duration.zero);
      expect(r.voice.ends, 1, reason: 'our hang-up is closing the media');
      final theirs = r.call.handleCallSignal('peer', 'end', callId);
      await Future<void>.delayed(Duration.zero);
      expect(r.voice.ends, 1, reason: 'their end started a second teardown');

      gate.complete();
      await ours;
      await theirs;
      expect(r.c.read(callProvider).status, CallStatus.idle);
      expect(r.voice.ends, 1);
      expect(r.levels.resets, 1, reason: 'the call was cleaned up twice');
      expect(r.call.lastEndCause, CallEndCause.localHangup);
      expect(_Api.records, [CallOutcome.cancelled.name],
          reason: 'we hung up first: the line says we cancelled it');
    });

    test('a busy answer during our hang-up is left to the hang-up', () async {
      final r = rig();
      await r.call.startCall('peer');
      final callId = r.c.read(callProvider).callId!;
      final gate = r.voice.gate = Completer<void>();

      final ours = r.call.endCall();
      await Future<void>.delayed(Duration.zero);
      await r.call.handleCallSignal('peer', 'busy', callId);
      await Future<void>.delayed(Duration.zero);
      expect(r.levels.resets, 0, reason: 'the busy tore the call down itself');

      gate.complete();
      await ours;
      await Future<void>.delayed(Duration.zero);
      expect(r.levels.resets, 1);
      expect(r.call.lastEndCause, CallEndCause.localHangup);
      expect(_Api.records, [CallOutcome.cancelled.name]);
    });

    // The second end lands at every point of our hang-up's teardown in turn,
    // its tail (after the cause is read) included.
    const live = CallState(
      status: CallStatus.active,
      peerId: 'peer',
      callId: 'c1',
      direction: CallDirection.incoming,
    );
    final seconds = <String, Future<void> Function(CallNotifier)>{
      'their end': (n) => n.handleCallSignal('peer', 'end', 'c1'),
      'a busy': (n) => n.handleCallSignal('peer', 'busy', 'c1'),
      'a reject': (n) => n.handleCallSignal('peer', 'reject', 'c1'),
      'answered elsewhere': (n) =>
          n.handleCallSignal('peer', 'answered_elsewhere', 'c1'),
      'the link giving out': (n) => n.debugLinkGaveOut('test'),
      'the peer leaving the relay': (n) => n.handlePeerDisconnected('peer'),
    };
    for (final e in seconds.entries) {
      test('${e.key} at any point of our hang-up changes nothing', () async {
        var points = 0;
        for (var hops = 0;; hops++) {
          final r = rig(live: live);
          var done = false;
          final ours = r.call.endCall().then((_) => done = true);
          for (var i = 0; i < hops; i++) {
            await Future<void>.microtask(() {});
          }
          if (done) break;
          points++;
          await e.value(r.call);
          await ours;
          await Future<void>.delayed(Duration.zero);
          final at = 'after $hops hops';
          expect(r.c.read(callProvider).status, CallStatus.idle, reason: at);
          expect(r.voice.ends, 1, reason: '$at: media closed twice');
          expect(r.levels.resets, 1, reason: '$at: cleaned up twice');
          expect(r.call.lastEndCause, CallEndCause.localHangup, reason: at);
          expect(r.c.read(lostCallProvider), isNull,
              reason: '$at: our own hang-up never lingers as a lost call');
        }
        expect(points, greaterThan(3), reason: 'the teardown was never caught');
      });
    }

    // Their device lost the call and rings again: ours is torn down first.
    group('while a lost call is replaced', () {
      Future<({ProviderContainer c, _FakeVoice voice, _Levels levels})>
          replacing() async {
        final r = rig(live: live, lapsing: true);
        r.voice.gate = Completer<void>();
        await r.call.handleCallSignal('peer', 'invite', '{"call_id":"c2"}');
        await Future<void>.delayed(Duration.zero);
        expect(r.voice.ends, 1, reason: 'the lost call is being closed');
        return (c: r.c, voice: r.voice, levels: r.levels);
      }

      test('the lost call\'s own end changes nothing and theirs rings',
          () async {
        final r = await replacing();
        final call = r.c.read(callProvider.notifier);
        final end = call.handleCallSignal('peer', 'end', 'c1');
        await Future<void>.delayed(Duration.zero);
        r.voice.gate!.complete();
        await end;
        await Future<void>.delayed(Duration.zero);
        expect(r.voice.ends, 1);
        expect(r.levels.resets, 1);
        expect(r.c.read(callProvider).status, CallStatus.ringing);
        expect(r.c.read(callProvider).callId, 'c2');
      });

      test('an end naming the waiting invite still cancels it', () async {
        final r = await replacing();
        final call = r.c.read(callProvider.notifier);
        await call.handleCallSignal('peer', 'end', 'c2');
        r.voice.gate!.complete();
        await Future<void>.delayed(Duration.zero);
        await Future<void>.delayed(Duration.zero);
        expect(r.voice.ends, 1);
        expect(r.c.read(callProvider).status, CallStatus.idle,
            reason: 'a cancelled invite must not ring');
      });
    });

    test('the next call ends as usual after a crossed teardown', () async {
      final r = rig(live: live);
      final ours = r.call.endCall();
      final theirs = r.call.handleCallSignal('peer', 'end', 'c1');
      await ours;
      await theirs;
      expect(r.call.lastEndCause, CallEndCause.localHangup);

      await r.call.startCall('peer');
      final next = r.c.read(callProvider).callId!;
      await r.call.handleCallSignal('peer', 'end', next);
      expect(r.c.read(callProvider).status, CallStatus.idle);
      expect(r.call.lastEndCause, CallEndCause.remoteEnd);
      expect(r.voice.ends, 2);
      expect(r.levels.resets, 2);
    });
  });
}

class _Call extends CallNotifier {
  _Call(this.voice, this.live, {this.lapsing = false});
  final _FakeVoice voice;
  final CallState? live;
  final bool lapsing;

  @override
  bool get callLinkLapsing => lapsing;

  @override
  CallState build() => live ?? super.build();

  @override
  VoiceService createVoiceService() => voice;
}

/// Media that needs no WebRTC; its close waits on [gate] when one is set.
class _FakeVoice extends VoiceService {
  _FakeVoice() : super(localPeerId: 'me');
  int ends = 0;
  Completer<void>? gate;

  @override
  Future<void> endCall() async {
    ends++;
    await gate?.future;
  }
}

/// Counts `_cleanup` runs: it resets the call's meters once per teardown.
class _Levels extends CallLevelNotifier {
  int resets = 0;

  @override
  void reset() {
    resets++;
    super.reset();
  }
}

class _NotInRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState();
}

class _Api implements RustLibApi {
  /// The outcome of every call line written, in order.
  static final records = <String>[];

  @override
  Future<void> crateApiStorageRecordDmCall({required CallRecord record}) async =>
      records.add(record.outcome);

  @override
  dynamic noSuchMethod(Invocation invocation) {
    final name = invocation.memberName.toString();
    return name.contains('crateApi')
        ? Future<void>.value()
        : super.noSuchMethod(invocation);
  }
}
