import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/dm_stage.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/core/services/recording_service.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;

/// What kind of session this recording is announced to.
enum RecordingScope { none, dmCall, voiceChannel }

class RecordingState {
  final bool isMyRecording;
  final DateTime? myStartedAt;
  final String? myFilePath;
  final RecordingScope scope;

  /// Peer IDs currently broadcasting that they are recording.
  final Set<String> remoteRecorders;

  /// Last finished local recording — used to show a "Saved to ..." toast.
  final RecordingResult? lastFinished;

  /// Last error from start/stop — UI may show as toast.
  final String? lastError;

  const RecordingState({
    this.isMyRecording = false,
    this.myStartedAt,
    this.myFilePath,
    this.scope = RecordingScope.none,
    this.remoteRecorders = const {},
    this.lastFinished,
    this.lastError,
  });

  RecordingState copyWith({
    bool? isMyRecording,
    DateTime? myStartedAt,
    String? myFilePath,
    RecordingScope? scope,
    Set<String>? remoteRecorders,
    RecordingResult? lastFinished,
    String? lastError,
    bool clearStartedAt = false,
    bool clearFilePath = false,
    bool clearLastFinished = false,
    bool clearLastError = false,
  }) {
    return RecordingState(
      isMyRecording: isMyRecording ?? this.isMyRecording,
      myStartedAt: clearStartedAt ? null : (myStartedAt ?? this.myStartedAt),
      myFilePath: clearFilePath ? null : (myFilePath ?? this.myFilePath),
      scope: scope ?? this.scope,
      remoteRecorders: remoteRecorders ?? this.remoteRecorders,
      lastFinished:
          clearLastFinished ? null : (lastFinished ?? this.lastFinished),
      lastError: clearLastError ? null : (lastError ?? this.lastError),
    );
  }

  /// Convenience: is any peer (including me) recording right now?
  bool get anyoneRecording => isMyRecording || remoteRecorders.isNotEmpty;
}

/// One rule (#171): a recording lasts as long as the stage it was started
/// from. Started while we share, it films that share (following a change of
/// source) and ends with it; started while we only watch, it films Hollow's
/// window and ends with the DM stage or the room. Either way it ends with the
/// call, through the usual stop and its "Saved to" toast.
class RecordingNotifier extends Notifier<RecordingState> {
  /// Where this recording's start and stop are announced, fixed at start so a
  /// stop after the room or call is gone still reaches the same people.
  String? _dmPeer;
  String? _dmCallId;
  String? _vcServer;
  String? _vcChannel;

  /// The share the picture films, pinned at start: its owner and its track
  /// now; null = Hollow's window.
  ShareOwner? _filmedOwner;
  String? _filmedTrack;

  Future<void>? _starting;
  Future<void>? _stopping;

  @override
  RecordingState build() {
    void onShareTrack() => _followShare();
    ShareCapture.ownShares.addListener(onShareTrack);
    ref.onDispose(() => ShareCapture.ownShares.removeListener(onShareTrack));
    ref.listen<CallState>(callProvider, (_, _) => _checkStage());
    ref.listen<VoiceChannelState>(voiceChannelProvider, (was, now) {
      _checkStage();
      _tellNewcomers(was, now);
    });
    ref.listen<String?>(dmStageOpenedProvider, (_, _) => _checkStage());
    return const RecordingState();
  }

  /// Start a local recording. If a DM call or voice channel is currently
  /// active, also broadcasts a `recording_start` signal to all participants.
  Future<void> startRecording() async {
    if (state.isMyRecording || ref.read(voiceChannelProvider).isSilent) return;
    final started = Completer<void>();
    _starting = started.future;
    try {
      await _start();
    } finally {
      started.complete();
      if (identical(_starting, started.future)) _starting = null;
    }
    // The stage may have ended, or the share moved, while the recorder started.
    _checkStage();
    _followShare();
  }

  Future<void> _start() async {
    // Optimistic: flip the UI to "recording" immediately so Stop is active while
    // native setup completes (ScreenCaptureKit can take ~1-2s).
    final scope = _detectActiveScope();
    _pinTargets(scope);
    final shares = ShareCapture.ownShares;
    _filmedOwner = shares.newest;
    _filmedTrack = shares.trackOf(_filmedOwner);
    state = state.copyWith(
      isMyRecording: true,
      myStartedAt: DateTime.now(),
      scope: scope,
      clearLastError: true,
      clearLastFinished: true,
    );

    try {
      // Windows: point the recorder at the devices Hollow actually uses; the
      // eConsole defaults recorded the wrong endpoints for a non-default headset (#53).
      await RecordingService.instance.start(
        renderDeviceId: ref.read(audioOutputDeviceProvider).valueOrNull,
        captureDeviceId: ref.read(audioInputDeviceProvider).valueOrNull,
        videoTrackId: _filmedTrack,
      );
    } catch (e) {
      // Roll back the optimistic flip on failure.
      state = state.copyWith(
        isMyRecording: false,
        clearStartedAt: true,
        clearFilePath: true,
        scope: RecordingScope.none,
        lastError: e.toString(),
      );
      debugPrint('[REC] start failed: $e');
      return;
    }

    // Intentionally do NOT update myStartedAt here: it would jump the timer to
    // the native-start moment and the elapsed counter would snap backwards.
    state = state.copyWith(
      myFilePath: RecordingService.instance.currentFilePath,
    );

    _broadcastRecordingState(true);
  }

  /// Stop the local recording and finalize the MP4, broadcasting a stop signal
  /// and storing the file in [state.lastFinished] for the "Saved to ..." toast.
  Future<void> stopRecording() {
    // A user Stop and an auto-stop at the same instant are one stop: one
    // announcement, one native stop.
    final inFlight = _stopping;
    if (inFlight != null) return inFlight;
    final stop = _stop();
    _stopping = stop;
    return stop.whenComplete(() {
      if (identical(_stopping, stop)) _stopping = null;
    });
  }

  Future<void> _stop() async {
    // A stop pressed while the recorder starts waits for it, or the recorder
    // would come up after the UI said it stopped.
    final starting = _starting;
    if (starting != null) await starting;
    if (!state.isMyRecording) return;

    // Broadcast first so peers' REC indicators clear promptly even if
    // ffmpeg finalize takes a moment.
    _broadcastRecordingState(false);

    RecordingResult? result;
    try {
      result = await RecordingService.instance.stop();
    } catch (e) {
      state = state.copyWith(lastError: e.toString());
      debugPrint('[REC] stop failed: $e');
    }

    state = state.copyWith(
      isMyRecording: false,
      clearStartedAt: true,
      clearFilePath: true,
      scope: RecordingScope.none,
      lastFinished: result,
    );
    _filmedOwner = null;
    _filmedTrack = null;
  }

  void _pinTargets(RecordingScope scope) {
    _dmPeer = _dmCallId = _vcServer = _vcChannel = null;
    if (scope == RecordingScope.dmCall) {
      final call = ref.read(callProvider);
      _dmPeer = call.peerId;
      _dmCallId = call.callId;
    } else if (scope == RecordingScope.voiceChannel) {
      final vc = ref.read(voiceChannelProvider);
      _vcServer = vc.currentServerId;
      _vcChannel = vc.currentChannelId;
    }
  }

  /// Whether the stage this recording was started from is still up.
  bool _stageStillUp() {
    switch (state.scope) {
      case RecordingScope.dmCall:
        final call = ref.read(callProvider);
        return call.callId == _dmCallId &&
            dmStageUp(call, ref.read(dmStageOpenedProvider));
      case RecordingScope.voiceChannel:
        final vc = ref.read(voiceChannelProvider);
        // The AFK room opens no microphone, the recorder's own included (#109).
        return vc.isInVoiceChannel &&
            !vc.isSilent &&
            vc.currentServerId == _vcServer &&
            vc.currentChannelId == _vcChannel;
      case RecordingScope.none:
        return true;
    }
  }

  /// The start was announced to who sat there then. Someone who comes later, or is moved
  /// in (#109), is told too; who knows already ignores it.
  void _tellNewcomers(VoiceChannelState? was, VoiceChannelState now) {
    final server = _vcServer, channel = _vcChannel;
    if (was == null ||
        server == null ||
        channel == null ||
        !state.isMyRecording ||
        _starting != null ||
        _stopping != null ||
        state.scope != RecordingScope.voiceChannel) {
      return;
    }
    final before = was.getParticipants(server, channel);
    if (now.getParticipants(server, channel).any((p) => !before.contains(p))) {
      _broadcastRecordingState(true);
    }
  }

  void _checkStage() {
    if (!state.isMyRecording || _starting != null) return;
    if (!_stageStillUp()) _autoStop();
  }

  /// A recording of our share follows it to a new source and ends with it.
  void _followShare() {
    final filmed = _filmedTrack;
    if (!state.isMyRecording || _starting != null || filmed == null) return;
    final now = ShareCapture.ownShares.trackOf(_filmedOwner);
    if (now == null) {
      _autoStop();
    } else if (now != filmed) {
      _filmedTrack = now;
      unawaited(RecordingService.instance.followTrack(now));
    }
  }

  void _autoStop() => unawaited(stopRecording());

  /// Called by call_provider / voice_channel_provider when a remote peer
  /// sends a `recording_start` signal.
  void onRemoteRecordingStart(String peerId) {
    if (state.remoteRecorders.contains(peerId)) return;
    state = state.copyWith(
      remoteRecorders: {...state.remoteRecorders, peerId},
    );
  }

  void onRemoteRecordingStop(String peerId) {
    if (!state.remoteRecorders.contains(peerId)) return;
    final next = {...state.remoteRecorders}..remove(peerId);
    state = state.copyWith(remoteRecorders: next);
  }

  /// Drops every remote recorder [gone] names: their call is over.
  void dropRemoteRecorders(bool Function(String peerId) gone) =>
      state.remoteRecorders.where(gone).toList().forEach(onRemoteRecordingStop);

  /// Drop all remote-recording state for a peer that disconnected.
  void onPeerDisconnected(String peerId) => onRemoteRecordingStop(peerId);

  /// Clear the "saved" toast trigger after the UI shows it.
  void acknowledgeLastFinished() {
    if (state.lastFinished == null) return;
    state = state.copyWith(clearLastFinished: true);
  }

  void acknowledgeLastError() {
    if (state.lastError == null) return;
    state = state.copyWith(clearLastError: true);
  }

  RecordingScope _detectActiveScope() {
    final call = ref.read(callProvider);
    if (call.status == CallStatus.active || call.status == CallStatus.connecting) {
      return RecordingScope.dmCall;
    }
    final vc = ref.read(voiceChannelProvider);
    if (vc.isInVoiceChannel) return RecordingScope.voiceChannel;
    return RecordingScope.none;
  }

  void _broadcastRecordingState(bool recording) {
    final scope = state.scope;

    final type = recording ? 'recording_start' : 'recording_stop';
    final payload = jsonEncode({
      'recording': recording,
      'timestamp': DateTime.now().millisecondsSinceEpoch,
    });

    if (scope == RecordingScope.dmCall) {
      final peerId = _dmPeer;
      if (peerId == null) return;
      final announce = debugAnnounce;
      if (announce != null) return announce(type, peerId: peerId);
      _send(() => network_api.callSendSignal(
            peerId: peerId,
            signalType: type,
            payload: payload,
          ));
      return;
    }

    if (scope == RecordingScope.voiceChannel) {
      final serverId = _vcServer;
      final channelId = _vcChannel;
      if (serverId == null || channelId == null) return;
      final announce = debugAnnounce;
      if (announce != null) return announce(type, serverId: serverId);
      // Broadcast-class state signal (like camera_state): Rust fans ONE MLS
      // broadcast to the whole group, so a per-peer loop would emit N duplicates.
      _send(() => network_api.voiceChannelSendSignal(
            serverId: serverId,
            channelId: channelId,
            peerId: '',
            signalType: type,
            payload: payload,
          ));
    }
  }

  /// Test seam: records the announcements instead of sending them.
  @visibleForTesting
  void Function(String type, {String? peerId, String? serverId})?
      debugAnnounce;

  void _send(Future<void> Function() action) {
    // Fire-and-forget; signaling errors are logged but don't block the UI.
    try {
      action().catchError((e) {
        debugPrint('[REC] signal send failed: $e');
      });
    } catch (e) {
      debugPrint('[REC] signal send failed: $e');
    }
  }
}

final recordingProvider =
    NotifierProvider<RecordingNotifier, RecordingState>(RecordingNotifier.new);
