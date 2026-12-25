/// "Record the call" (#171), one rule: a recording lasts as long as the stage
/// it was started from. Started while we share it films that share, follows a
/// change of source (#172) and ends with the share; started while we only
/// watch it films Hollow's window and ends with the DM stage or the room. Its
/// stop is announced to the people it was announced to at the start.
library;

import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/dm_stage.dart';
import 'package:hollow/src/core/providers/recording_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/core/services/recording_service.dart';

import 'helpers/test_app.dart';
import 'helpers/test_data.dart';

class _FakeRecorder extends RecordingService {
  _FakeRecorder() : super.internal();

  final List<String?> starts = [];
  final List<String> follows = [];
  int stops = 0;
  int stopCalls = 0;
  Completer<void>? startGate;
  Completer<void>? stopGate;
  bool _on = false;

  @override
  bool get isRecording => _on;

  @override
  Future<void> start({
    String? renderDeviceId,
    String? captureDeviceId,
    String? videoTrackId,
  }) async {
    starts.add(videoTrackId);
    final gate = startGate;
    if (gate != null) await gate.future;
    _on = true;
  }

  @override
  Future<void> followTrack(String videoTrackId) async =>
      follows.add(videoTrackId);

  @override
  Future<RecordingResult?> stop() async {
    stopCalls++;
    final gate = stopGate;
    if (gate != null) await gate.future;
    if (!_on) return null;
    _on = false;
    stops++;
    return const RecordingResult(
        filePath: '/rec/a.mp4',
        duration: Duration(seconds: 3),
        capturedSystemAudio: true);
  }
}

class _Call extends CallNotifier {
  final CallState initial;
  _Call(this.initial);
  @override
  CallState build() => initial;
  void set(CallState next) => state = next;
}

class _Room extends VoiceChannelNotifier {
  final VoiceChannelState initial;
  _Room(this.initial);
  @override
  VoiceChannelState build() => initial;
  void set(VoiceChannelState next) => state = next;
}

class _NoInput extends AudioInputDeviceNotifier {
  @override
  Future<String?> build() async => null;
}

class _NoOutput extends AudioOutputDeviceNotifier {
  @override
  Future<String?> build() async => null;
}

const _mira = kFriendPeerId1;
const _server = kServerId1;
const _channel = kVoiceChannelId;

final _inRoom = VoiceChannelState(
  currentServerId: _server,
  currentChannelId: _channel,
  joinedAt: DateTime(2026, 11, 28),
  participants: const {
    _server: {
      _channel: {kLocalPeerId, _mira}
    }
  },
);

final _dmCall = CallState(
  status: CallStatus.active,
  peerId: _mira,
  callId: 'c1',
  direction: CallDirection.outgoing,
  startedAt: DateTime(2026, 11, 28),
  remoteScreenSharing: true,
  watchingRemoteShare: true,
);

void main() {
  late _FakeRecorder recorder;
  late List<String> announced;

  setUp(() {
    recorder = _FakeRecorder();
    RecordingService.debugOverride = recorder;
    ShareCapture.ownShares.debugReset();
    announced = [];
  });
  tearDown(() {
    RecordingService.debugOverride = null;
    ShareCapture.ownShares.debugReset();
  });

  ProviderContainer container({CallState? call, VoiceChannelState? room}) {
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      callProvider.overrideWith(() => _Call(call ?? const CallState())),
      voiceChannelProvider
          .overrideWith(() => _Room(room ?? const VoiceChannelState())),
      audioInputDeviceProvider.overrideWith(_NoInput.new),
      audioOutputDeviceProvider.overrideWith(_NoOutput.new),
    ]));
    addTearDown(c.dispose);
    c.read(recordingProvider.notifier).debugAnnounce =
        (type, {peerId, serverId}) => announced.add('$type:${peerId ?? serverId}');
    return c;
  }

  Future<void> settle() async {
    for (var i = 0; i < 5; i++) {
      await Future<void>.delayed(Duration.zero);
    }
  }

  group('started while we share', () {
    test('films the share, follows a new source, ends with the share',
        () async {
      ShareCapture.ownShares.note(ShareOwner.room, 'share-1');
      final c = container(room: _inRoom);
      await c.read(recordingProvider.notifier).startRecording();
      expect(recorder.starts, ['share-1'],
          reason: 'the picture is what we share, never the whole screen');
      expect(c.read(recordingProvider).isMyRecording, isTrue);

      ShareCapture.ownShares.note(ShareOwner.room, 'share-2');
      await settle();
      expect(recorder.follows, ['share-2']);
      expect(c.read(recordingProvider).isMyRecording, isTrue);

      ShareCapture.ownShares.note(ShareOwner.room, null);
      await settle();
      expect(recorder.stops, 1, reason: 'the share ended, so did its recording');
      final rec = c.read(recordingProvider);
      expect(rec.isMyRecording, isFalse);
      expect(rec.lastFinished?.filePath, '/rec/a.mp4',
          reason: 'the usual "Saved to" toast reads this');
      expect(announced, ['recording_start:$_server', 'recording_stop:$_server']);
    });

    test('a share that ends while the recorder starts still stops it',
        () async {
      ShareCapture.ownShares.note(ShareOwner.room, 'share-1');
      final c = container(room: _inRoom);
      recorder.startGate = Completer<void>();
      final start = c.read(recordingProvider.notifier).startRecording();
      await settle();
      ShareCapture.ownShares.note(ShareOwner.room, null);
      await settle();
      recorder.startGate!.complete();
      await start;
      await settle();
      expect(recorder.stops, 1);
      expect(c.read(recordingProvider).isMyRecording, isFalse);
    });
  });

  // #109: the start is announced to who sits there then; a person moved in later would
  // otherwise be recorded unwarned.
  test('someone who comes into a recorded room is told', () async {
    final c = container(room: _inRoom);
    final room = c.read(voiceChannelProvider.notifier) as _Room;
    VoiceChannelState sits(Set<String> who, {String room = _channel}) =>
        _inRoom.copyWith(participants: {
          _server: {
            _channel: {kLocalPeerId, _mira},
            room: who,
          }
        });
    await c.read(recordingProvider.notifier).startRecording();
    announced.clear();
    room.set(sits({kLocalPeerId, _mira, 'late'}));
    expect(announced, ['recording_start:$_server']);
    room.set(sits({kLocalPeerId, _mira}));
    room.set(sits({'elsewhere'}, room: 'other'));
    expect(announced, hasLength(1), reason: 'a leave, or another room');
    await c.read(recordingProvider.notifier).stopRecording();
    announced.clear();
    room.set(sits({kLocalPeerId, _mira, 'later'}));
    expect(announced, isEmpty);
  });

  test('a room that turns into the silent AFK room ends the recording',
      () async {
    final c = container(room: _inRoom);
    await c.read(recordingProvider.notifier).startRecording();
    (c.read(voiceChannelProvider.notifier) as _Room)
        .set(_inRoom.copyWith(isSilent: true));
    await settle();
    expect(recorder.stops, 1);
  });

  group('started while we only watch', () {
    test('films our window and keeps going while the room lasts', () async {
      final c = container(room: _inRoom);
      await c.read(recordingProvider.notifier).startRecording();
      expect(recorder.starts, [null], reason: "null = Hollow's own window");

      // Someone else's share coming and going is not our stage ending, and
      // our own share starting later does not move the picture.
      ShareCapture.ownShares.note(ShareOwner.room, 'share-1');
      ShareCapture.ownShares.note(ShareOwner.room, null);
      await settle();
      expect(recorder.follows, isEmpty);
      expect(recorder.stops, 0);

      (c.read(voiceChannelProvider.notifier) as _Room)
          .set(const VoiceChannelState());
      await settle();
      expect(recorder.stops, 1, reason: 'we left the room');
      expect(announced.last, 'recording_stop:$_server',
          reason: 'announced to the room we left, from the pinned target');
    });

    test('a move to another room ends it', () async {
      final c = container(room: _inRoom);
      await c.read(recordingProvider.notifier).startRecording();
      (c.read(voiceChannelProvider.notifier) as _Room)
          .set(_inRoom.copyWith(currentChannelId: 'another-room'));
      await settle();
      expect(recorder.stops, 1);
    });

    test('in a DM it ends with the stage', () async {
      final c = container(call: _dmCall);
      await c.read(recordingProvider.notifier).startRecording();
      expect(recorder.starts, [null]);

      // Mira stops sharing: nothing holds the stage any more.
      (c.read(callProvider.notifier) as _Call).set(_dmCall.copyWith(
          remoteScreenSharing: false, watchingRemoteShare: false));
      await settle();
      expect(recorder.stops, 1);
      expect(announced, ['recording_start:$_mira', 'recording_stop:$_mira']);
    });

    test('in a DM a stage opened by hand keeps it going', () async {
      final c = container(call: _dmCall);
      c.read(dmStageOpenedProvider.notifier).state = 'c1';
      await c.read(recordingProvider.notifier).startRecording();
      (c.read(callProvider.notifier) as _Call).set(_dmCall.copyWith(
          remoteScreenSharing: false, watchingRemoteShare: false));
      await settle();
      expect(recorder.stops, 0, reason: 'the stage is still up');

      c.read(dmStageOpenedProvider.notifier).state = null;
      await settle();
      expect(recorder.stops, 1, reason: 'Back to the chat closed the stage');
    });

    test('the call ending ends it', () async {
      final c = container(call: _dmCall);
      c.read(dmStageOpenedProvider.notifier).state = 'c1';
      await c.read(recordingProvider.notifier).startRecording();
      (c.read(callProvider.notifier) as _Call).set(const CallState());
      await settle();
      expect(recorder.stops, 1);
    });
  });

  test('a stop pressed while the recorder starts waits for it', () async {
    final c = container(room: _inRoom);
    recorder.startGate = Completer<void>();
    final notifier = c.read(recordingProvider.notifier);
    final start = notifier.startRecording();
    final stop = notifier.stopRecording();
    recorder.startGate!.complete();
    await start;
    await stop;
    expect(recorder.stops, 1, reason: 'the recorder never outlives the UI');
    expect(c.read(recordingProvider).isMyRecording, isFalse);
  });

  test('a user Stop and an auto-stop at once stop and announce once',
      () async {
    ShareCapture.ownShares.note(ShareOwner.room, 'share-1');
    final c = container(room: _inRoom);
    final notifier = c.read(recordingProvider.notifier);
    await notifier.startRecording();
    recorder.stopGate = Completer<void>();
    final pressed = notifier.stopRecording();
    ShareCapture.ownShares.note(ShareOwner.room, null);
    await settle();
    recorder.stopGate!.complete();
    await pressed;
    await settle();
    expect(recorder.stopCalls, 1, reason: 'one native stop');
    expect(announced, ['recording_start:$_server', 'recording_stop:$_server'],
        reason: 'one stop announcement');
    expect(c.read(recordingProvider).isMyRecording, isFalse);
  });

  test("another owner's share never moves or ends this recording", () async {
    ShareCapture.ownShares.note(ShareOwner.room, 'share-1');
    final c = container(room: _inRoom);
    await c.read(recordingProvider.notifier).startRecording();
    ShareCapture.ownShares.note(ShareOwner.dmCall, 'dm-share');
    ShareCapture.ownShares.note(ShareOwner.dmCall, null);
    await settle();
    expect(recorder.follows, isEmpty);
    expect(recorder.stops, 0);
    expect(c.read(recordingProvider).isMyRecording, isTrue);
    ShareCapture.ownShares.note(ShareOwner.room, null);
    await settle();
    expect(recorder.stops, 1, reason: 'its own share ended');
  });
}
