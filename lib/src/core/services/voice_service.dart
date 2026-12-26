import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter/foundation.dart' show visibleForTesting;
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'camera_blur.dart';
import 'camera_lane.dart';
import 'camera_open.dart';
import 'camera_quality.dart';

import '../../rust/api/network.dart' as network_api;
import '../call_setup_trace.dart';
import 'frame_cryptor_service.dart';
import 'ice_privacy.dart';
import 'ice_repair.dart';
import 'ice_route_probe.dart';
import 'video_receiver_in_use.dart';
import 'input_gate.dart';
import 'voice_chain_native.dart';
import '../voice/voice_chain_settings.dart';
import '../providers/voice_level_provider.dart';
import 'call_delay.dart';
import 'local_speaking_detector.dart';
import 'mic_seal.dart';
import 'mic_swap.dart';
import 'overlay_mic.dart';
import 'pending_ice_queue.dart';
import 'sdp_sections.dart';
import 'remote_audio_guard.dart';
import 'voice_redirect_arm.dart';
import 'video_quality_ladder.dart';

/// Log to hollow_debug.log (visible in release builds).
void _log(String msg) {
  network_api.logFromDart(message: msg);
}

/// This media build was replaced by a newer one, or its call ended: what it
/// made is freed and it has no answer to give.
class MediaSuperseded implements Exception {
  const MediaSuperseded();

  @override
  String toString() => 'MediaSuperseded: a newer build or an end took over';
}

/// Manages a dedicated voice/video RTCPeerConnection for 1:1 calls.
///
/// Separate from [WebRtcService], which owns data-channel file transfers:
/// voice has no idle timeout, no keepalive, and its own ICE negotiation per
/// call, which is what makes media work across the internet where the data
/// channel's path does not carry it.
class VoiceService {
  final String localPeerId;

  /// ICE configuration (STUN + TURN). Updated by CallNotifier.
  Map<String, dynamic> iceServers;

  /// The call leg's config for its peer (`IceConfigNotifier.forPeer`), read
  /// when the leg is built; [iceServers] only when unset.
  Map<String, dynamic> Function(String peerId)? iceConfigFor;

  /// The current leg was built relay-only (HOL-SEC-237): only relay
  /// candidates may leave, in SDP or trickled.
  bool _relayOnly = false;

  /// Whether the call's current connection was built relay-only.
  bool get relayOnly => _relayOnly;

  String _outgoingSdp(String sdp) =>
      _relayOnly ? scrubSdpForRelayOnly(sdp) : sdp;

  RTCPeerConnection? _pc;
  MediaStream? _localStream;
  String? _activePeerId;
  String? _activeCallId;
  bool _isMuted = false;

  /// How loud the far side plays this call (deafen = 0.0).
  double _remoteVolume = 1.0;

  /// Whether the far side's voices play from the Windows share redirect.
  final _redirect = VoiceRedirectArm<RTCRtpReceiver>();

  /// ICE candidates received before setRemoteDescription is called, keyed by
  /// the call they belong to. See [PendingIceQueue] for why the key matters.
  late final PendingIceQueue _pendingCandidates = PendingIceQueue(log: _log);
  bool _remoteDescriptionSet = false;

  MediaStream? _localVideoStream;
  bool _isVideoEnabled = false;
  bool _useFrontCamera = true;

  /// The running camera was flipped, so it is no longer the device it was
  /// opened by.
  bool _flipped = false;

  /// Nobody looks at this phone ([setAway]).
  bool _away = false;

  /// The saved camera choice, asked before every capture.
  Future<CameraMode> Function()? cameraModeFor;

  late final CameraLane _camera =
      CameraLane(log: (line) => _log('[HOLLOW-VOICE] $line'));

  /// The rungs our camera is sent on.
  List<VideoRung> get cameraLadderNow => _camera.ladder();

  /// The saved blur choice, asked before every capture.
  Future<bool> Function()? cameraBlurFor;

  /// The running camera's blur; null while no camera runs.
  void Function(CameraBlurLive? live)? onCameraBlur;
  void Function(CameraBlurProblem problem)? onCameraBlurProblem;

  /// The person lets this call see them without blur, or it ended.
  void Function(bool waived)? onCameraBlurWaived;

  late final CameraBlur _blur = CameraBlur(
    onLive: (live) => onCameraBlur?.call(live),
    onProblem: (problem) => onCameraBlurProblem?.call(problem),
    onDead: (id) => unawaited(_withCamera(() => _endFailedCamera(id))
        .catchError((Object e) => _log(
            '[HOLLOW-VOICE] Turning off the camera without its blur: $e'))),
    onWaived: (waived) => onCameraBlurWaived?.call(waived),
    onReading: (reading) =>
        _takeBlurAdvice(_camera.noteBlur(reading, viewers: 1)),
    log: (line) => _log('[HOLLOW-VOICE] $line'),
  );

  /// The camera's ladder moved; [started] when its sender is new, which begins
  /// at the start rung instead of the last one's place.
  void Function(List<VideoRung> ladder, {required bool started})?
      onCameraLadder;

  /// The camera was opened again by itself, or is off because it could not be;
  /// either way the call owner renegotiates.
  void Function(CameraChange change)? onCameraChange;

  /// Serializes [setVideo] so two `getUserMedia` calls cannot overlap on
  /// the same V4L2 device: that races the old capturer's teardown against the
  /// new one's start, which libwebrtc's RaceChecker aborts on Linux and which
  /// leaks the orphaned capture thread elsewhere.
  Future<void> _videoToggleLock = Future<void>.value();
  RTCVideoRenderer? _localRenderer;
  RTCVideoRenderer? _remoteRenderer;
  MediaStream? _remoteStream;
  /// True when `_remoteStream` is ours (createLocalMediaStream). A stream
  /// from `event.streams.first` belongs to libwebrtc and disposing it throws.
  bool _remoteStreamIsSynthetic = false;

  void Function(String peerId)? onConnected;

  /// Raw transport-state changes for the call's peer connection.
  ///
  /// Deliberately raw. Collapsing `disconnected`, `failed` and `closed` into
  /// one "the call is over" callback meant one side's Wi-Fi blip hung the call
  /// up on both machines, since `disconnected` only means ICE consent has gone
  /// unanswered for a couple of seconds. The hold-open policy lives in
  /// CallNotifier (see [LinkResilience]), and NOTHING in this service may end
  /// a call on its own.
  void Function(RTCPeerConnectionState state)? onTransportState;

  void Function(String peerId)? onRemoteVideoTrack;

  /// Set for the duration of our own teardown. `closed` is reported both when
  /// the remote end goes away and when we call `pc.close()`, and the policy
  /// owner reads it as terminal.
  bool _tearingDown = false;

  /// Preferred device IDs (set by CallNotifier from settings providers).
  String? preferredAudioInputDeviceId;
  String? preferredAudioOutputDeviceId;
  String? preferredCameraDeviceId;

  /// The voice chain's settings (noise suppression, EQ, dynamics; set by
  /// CallNotifier from voiceChainSettingsProvider). The chain runs in the
  /// native capture post-processor, post-AEC; while its noise suppression
  /// is on, WebRTC's own NS is dropped from the constraints, since double
  /// suppression means artifacts.
  VoiceChainSettings voiceChain = VoiceChainSettings.defaults;

  /// TRUE when the chain's noise suppression cannot run here (see
  /// [VoiceChainNative.noiseSuppressionDown]) and WebRTC's own NS was
  /// re-enabled: a call must never end up with NO noise suppression.
  bool _nsFallbackOn = false;

  /// WebRTC's own NS is wanted whenever the chain's isn't (or can't be)
  /// doing the job.
  bool get _wantWebrtcNs => !voiceChain.ns.on || _nsFallbackOn;

  /// Whether WebRTC's own NS stands in for the chain's (latched for the
  /// service's life once the chain could not run).
  bool get voiceChainFallbackOn => _nsFallbackOn;

  /// The chain's state at the last reconcile (`loading`, `ready`, ...), or
  /// null before one ran; [VoiceChainWatch] paces its checks by it.
  String? lastVoiceChainState;
  String? _lastVoiceChainKey;

  FrameCryptorService? _frameCryptor;
  FrameCryptorService? get frameCryptor => _frameCryptor;

  /// Builds the call's connection; tests hand in a fake.
  @visibleForTesting
  Future<RTCPeerConnection> Function(Map<String, dynamic> config) pcFactory =
      createPeerConnection;

  /// The native cryptor side a call builds on; tests hand in a fake.
  @visibleForTesting
  FrameCryptorFactory? debugCryptorFactory;

  @visibleForTesting
  set debugFrameCryptor(FrameCryptorService fc) => _frameCryptor = fc;

  Timer? _vadTimer;
  final Map<String, double> _prevEnergy = {};
  bool _localSpeaking = false;
  bool _remoteSpeaking = false;
  bool get isLocalSpeaking => _localSpeaking;
  bool get isRemoteSpeaking => _remoteSpeaking;
  void Function(bool localSpeaking, bool remoteSpeaking)? onSpeakingChanged;

  /// Voice levels 0..1 on every poll: ours from the capture meter, the peer's
  /// from inbound-rtp. 0 and 0 once the poll stops.
  void Function(double local, double remote)? onLevels;

  /// The level poll's period; [setPollInterval] changes it mid-call.
  Duration pollInterval = kVoicePollNormal;

  /// Whether the provider still has a call; null = assume yes.
  bool Function()? isCallLive;

  VoiceService({required this.localPeerId, Map<String, dynamic>? iceServers, String relayDomain = 'relay.anonlisten.com'})
      : iceServers = iceServers ?? _defaultIceServers(domain: relayDomain);

  bool get isMuted => _isMuted;
  bool get hasActiveCall => _pc != null;
  String? get activePeerId => _activePeerId;
  String? get activeCallId => _activeCallId;
  bool get isVideoEnabled => _isVideoEnabled;
  RTCVideoRenderer? get localRenderer => _localRenderer;
  RTCVideoRenderer? get remoteRenderer => _remoteRenderer;
  RTCPeerConnection? get peerConnection => _pc;

  /// Seat [pc] as the call's peer connection, before its remote description,
  /// as call setup leaves it; null drops it the way a teardown does.
  @visibleForTesting
  void debugAdoptPeerConnection(RTCPeerConnection? pc,
      {String? callId, MediaStream? localStream, String? peerId}) {
    _pc = pc;
    if (pc != null) _tearingDown = false;
    if (callId != null) _activeCallId = callId;
    if (localStream != null) _localStream = localStream;
    if (pc != null) _activePeerId ??= 'peer';
    if (pc != null && peerId != null) {
      _activePeerId = peerId;
      _watchTracks(pc, peerId);
    }
  }

  final Expando<RemoteAudioGuard> _audioGuards = Expando('audioGuard');

  /// The call plays, and applies every description, through its connection's
  /// one guard.
  RemoteAudioGuard _audioGuard(RTCPeerConnection pc) => _audioGuards[pc] ??=
      RemoteAudioGuard(pc,
          volumeOf: (_) => _remoteVolume,
          name: _activePeerId ?? '',
          cryptors: () => _frameCryptor,
          onUnopened: _onVoiceUnopened,
          log: _log);

  /// Into the same heal as a decryptor that fails. With no key the call's owner
  /// puts it on again (`onSframeHealNeeded`).
  void _onVoiceUnopened(bool keyed) {
    if (keyed) unawaited(rebindSframeReceivers());
    onSframeHealNeeded?.call();
  }

  @visibleForTesting
  RemoteAudioGuard? get debugAudioGuard =>
      _pc == null ? null : _audioGuard(_pc!);

  void _watchTracks(RTCPeerConnection pc, String peerId) => pc.onTrack =
      (event) => _audioGuard(pc).track(() => _onRemoteTrack(pc, peerId, event));

  /// Audio quality preset; controls Opus bitrate and stereo via SDP munging.
  int opusBitrate = 96000;     // default: 96 kbps (voice)
  bool opusStereo = false;     // default: mono

  /// Counts [createOffer], [handleOffer] and [endCall], each of which owns the
  /// media from its start on. A step that waited (an unanswered microphone
  /// prompt can outlast a hang-up and a redial) compares it before it keeps or
  /// touches anything: the newer owner's teardown ran before it had landed.
  int _build = 0;

  void _checkBuild(int build) {
    if (build != _build) throw const MediaSuperseded();
  }

  /// getUserMedia for [build]; a capture that lands too late is freed here,
  /// since nothing else knows of it.
  Future<MediaStream> _capture(
      int build, Map<String, dynamic> constraints) async {
    final stream = await navigator.mediaDevices.getUserMedia(constraints);
    if (build == _build) return stream;
    _log('[HOLLOW-VOICE] Freeing a capture its call did not wait for');
    try {
      await _stopTracksAndDispose(stream);
    } catch (e) {
      _log('[HOLLOW-VOICE] late capture dispose failed (ignored): $e');
    }
    throw const MediaSuperseded();
  }

  // SDP: offer / answer / ICE

  /// Creates the initial SDP offer for a DM call. Audio only, always: the
  /// call's key comes after its connection, so a camera could not be sealed
  /// yet, and [setVideo] on a fresh transceiver makes the remote `onTrack`
  /// fire reliably.
  ///
  /// Media is captured BEFORE the peer connection exists, so ICE gathering
  /// starts with tracks already available and the PC-to-offer window stays
  /// under about 15 ms.
  Future<String> createOffer(String peerId, String callId) async {
    _log('[HOLLOW-VOICE] Creating offer for $peerId call=$callId');

    // Tear down any prior session's media BEFORE capturing new media: capture
    // overwrites the stream fields, so a re-entrant call would orphan the
    // previous streams and their mic/V4L2 capturers.
    final build = ++_build;
    await _teardownMedia(keepCandidatesForCallId: callId);
    _checkBuild(build);

    _activePeerId = peerId;
    _activeCallId = callId;

    try {
      await _captureLocalAudio(build);
      _checkBuild(build);
      CallSetupTrace.markCurrent(CallSetupTrace.kGumAudio);

      await _initPeerConnection(build, peerId, callId);
      CallSetupTrace.markCurrent(CallSetupTrace.kPc);
      await _addLocalAudioTracks(build);
      _checkBuild(build);

      final offer = await _pc!.createOffer();
      _checkBuild(build);
      final mungedOffer = _mungeOpusParams(offer.sdp!);
      CallSetupTrace.markCurrent(CallSetupTrace.kSdp);
      await _audioGuard(_pc!).setLocal(
          RTCSessionDescription(mungedOffer, offer.type));
      _checkBuild(build);
      // Gathering starts here, not at createPeerConnection.
      CallSetupTrace.markCurrent(CallSetupTrace.kSld);

      _log('[HOLLOW-VOICE] Offer created, SDP length=${mungedOffer.length}');
      _dumpSdp('OFFER-OUT', mungedOffer);
      return _outgoingSdp(mungedOffer);
    } catch (e) {
      // A throw mid-setup leaves a partially-built PC and capturers
      // stranded. Tear them down before propagating, or their thread-sets
      // leak.
      if (build != _build) throw const MediaSuperseded();
      _log('[HOLLOW-VOICE] createOffer failed, tearing down: $e');
      await endCall();
      rethrow;
    }
  }

  /// Handles an incoming SDP offer (answerer side) and returns the answer.
  /// Audio only, as [createOffer].
  ///
  /// Media is captured BEFORE the peer connection is created (see
  /// createOffer).
  Future<String> handleOffer(
    String peerId,
    String callId,
    String sdp,
  ) async {
    _log('[HOLLOW-VOICE] Handling offer from $peerId call=$callId');
    // Before any teardown or capture: a refused offer changes nothing here.
    checkSdpSections(sdp);

    // Tear down any prior session's media BEFORE capturing new media (see
    // createOffer), or a second inbound offer during the capture window
    // orphans the first session.
    final build = ++_build;
    await _teardownMedia(keepCandidatesForCallId: callId);
    _checkBuild(build);

    _activePeerId = peerId;
    _activeCallId = callId;

    _dumpSdp('OFFER-IN', sdp);

    try {
      await _captureLocalAudio(build);
      _checkBuild(build);
      CallSetupTrace.markCurrent(CallSetupTrace.kGumAudio);

      await _initPeerConnection(build, peerId, callId);
      CallSetupTrace.markCurrent(CallSetupTrace.kPc);
      await _addLocalAudioTracks(build);
      _checkBuild(build);

      // Record the BASELINE ICE credentials even though this is not a
      // restart: without one the callee has no remembered ufrag, its FIRST
      // renegotiation reads as "nothing changed", and restart detection
      // misses it. The callee's SFrame was then never re-asserted after a
      // recovery: silent in one direction, undecryptable in the other.
      _noteRemoteIceCredentials(sdp);
      await _audioGuard(_pc!).setRemote(RTCSessionDescription(sdp, 'offer'));
      _checkBuild(build);
      _remoteDescriptionSet = true;
      await _flushPendingCandidates();
      _checkBuild(build);

      final answer = await _pc!.createAnswer();
      _checkBuild(build);
      final mungedAnswer = _mungeOpusParams(answer.sdp!);
      CallSetupTrace.markCurrent(CallSetupTrace.kSdp);
      await _audioGuard(_pc!).setLocal(
          RTCSessionDescription(mungedAnswer, answer.type));
      _checkBuild(build);
      // Gathering starts here, not at createPeerConnection.
      CallSetupTrace.markCurrent(CallSetupTrace.kSld);

      _log('[HOLLOW-VOICE] Answer created, SDP length=${mungedAnswer.length}');
      _dumpSdp('ANSWER-OUT', mungedAnswer);
      return _outgoingSdp(mungedAnswer);
    } catch (e) {
      // setRemoteDescription on an unsupported-codec SDP is a classic throw
      // point; dispose the partial PC and capturers before propagating.
      if (build != _build) throw const MediaSuperseded();
      _log('[HOLLOW-VOICE] handleOffer failed, tearing down: $e');
      await endCall();
      rethrow;
    }
  }

  /// Creates a renegotiation offer on an existing voice PC; null with no PC.
  Future<String?> createRenegotiationOffer() async {
    if (_pc == null) {
      _log('[HOLLOW-VOICE] createRenegotiationOffer: no PC');
      return null;
    }

    // A previously failed inbound renegotiation can leave the PC in
    // have-remote-offer, where createOffer errors out forever. Roll the
    // stale remote offer back to stable first.
    final ss = _pc!.signalingState;
    if (ss == RTCSignalingState.RTCSignalingStateHaveRemoteOffer ||
        ss == RTCSignalingState.RTCSignalingStateHaveRemotePrAnswer) {
      _log('[HOLLOW-VOICE] createRenegotiationOffer: signaling state $ss — '
          'rolling back stale remote offer');
      try {
        await _audioGuard(_pc!).setRemote(RTCSessionDescription('', 'rollback'));
      } catch (_) {
        try {
          await _audioGuard(_pc!)
              .setLocal(RTCSessionDescription('', 'rollback'));
        } catch (e) {
          _log('[HOLLOW-VOICE] Rollback before offer failed: $e');
        }
      }
    }

    await _offerVideoAsVp8Only(_pc!);
    final pc = _pc!;
    final seq = (_offerSeq[pc] ?? 0) + 1;
    _offerSeq[pc] = seq;
    await stopRetiredSections(pc, _sectionBook(pc), () => _settled(pc));
    final created = await _offerStep(pc, seq, pc.createOffer());
    // Every offer and answer is munged, re-offers too: libwebrtc writes its
    // default fmtp each time, and the peer's encoder follows what we ask.
    final offer =
        RTCSessionDescription(_mungeOpusParams(created.sdp!), created.type);
    await _offerStep(pc, seq, _describe(pc, offer));

    _log('[HOLLOW-VOICE] Renegotiation offer created, SDP length=${offer.sdp?.length}');
    _dumpSdp('RENEG-OFFER-OUT', offer.sdp!);
    return _outgoingSdp(offer.sdp!);
  }

  /// Per connection: a camera or microphone between `addTrack` and its cryptor.
  final Expando<Future<void>> _sealing = Expando('sealing');

  /// Applies our own description [d]. One made while a sender was on its way to
  /// its cryptor may let it out, so it waits for the seal, and fails when that
  /// never comes.
  Future<void> _describe(RTCPeerConnection pc, RTCSessionDescription d) async {
    await _sealing[pc]?.timeout(nativeStepBound);
    await _audioGuard(pc).setLocal(d);
  }

  /// Runs [body], which adds a sender to [pc] and seals it, with our own
  /// descriptions held back. A camera and a microphone may be under way at once.
  Future<T> _whileSealing<T>(
      RTCPeerConnection pc, Future<T> Function() body) async {
    final mine = Completer<void>();
    final before = _sealing[pc];
    final all = before == null
        ? mine.future
        : Future.wait([before, mine.future]).then<void>((_) {});
    _sealing[pc] = all;
    try {
      return await body();
    } finally {
      mine.complete();
      if (identical(_sealing[pc], all)) _sealing[pc] = null;
    }
  }

  /// Per connection: re-offers begun, so a native step that answers late
  /// knows whether a newer one has taken over.
  final Expando<int> _offerSeq = Expando('offerSeq');

  /// [step] of re-offer [seq], bounded by [nativeStepBound]; past it, it
  /// throws and the call is not left as it stands (see the voice channel
  /// twin): a step that lands later has an unsent offer rolled back and asks
  /// the call owner to offer again ([onMicResent]); one that never lands asks
  /// for a media rebuild.
  Future<T> _offerStep<T>(RTCPeerConnection pc, int seq, Future<T> step) async {
    try {
      return await step.timeout(nativeStepBound);
    } on TimeoutException {
      var landed = false;
      unawaited(step.then<void>((_) {}, onError: (_) {}).then((_) async {
        landed = true;
        bool current() => identical(_pc, pc) && _offerSeq[pc] == seq;
        if (!current()) return;
        if (pc.signalingState ==
            RTCSignalingState.RTCSignalingStateHaveLocalOffer) {
          try {
            await _audioGuard(pc)
                .setLocal(RTCSessionDescription('', 'rollback'));
          } catch (_) {}
        }
        if (!current()) return;
        _log('[HOLLOW-VOICE] A late re-offer step landed, offering again');
        onMicResent?.call();
      }));
      Timer(nativeStepBound, () {
        if (landed || !identical(_pc, pc)) return;
        _log('[HOLLOW-VOICE] A re-offer step never answered; asking for a '
            'media rebuild');
        onMediaRebuildWanted?.call();
      });
      rethrow;
    }
  }

  /// Handles a renegotiation offer on an existing voice PC; null with no PC.
  Future<String?> handleRenegotiationOffer(String sdp) async {
    if (_pc == null) {
      _log('[HOLLOW-VOICE] handleRenegotiationOffer: no PC');
      return null;
    }

    _dumpSdp('RENEG-OFFER-IN', sdp);
    checkSdpSections(sdp);
    final pc = _pc!;
    // The peer offering again is its own heal; this offer is judged afresh.
    _peerVoiceWatch?.cancel();
    final peerVoiceLost = _sectionBook(pc).peerSendsOnStopped(sdpSendingMids(sdp));

    try {
      final iceRestarted = _noteRemoteIceCredentials(sdp);
      final RTCSessionDescription answer;
      _applyingRemote[pc] = (_applyingRemote[pc] ?? 0) + 1;
      try {
        await _audioGuard(pc).setRemote(RTCSessionDescription(sdp, 'offer'));
        _remoteDescriptionSet = true;
        final created = await pc.createAnswer();
        answer =
            RTCSessionDescription(_mungeOpusParams(created.sdp!), created.type);
        await _describe(pc, answer);
      } finally {
        _applyingRemote[pc] = (_applyingRemote[pc] ?? 1) - 1;
      }
      if (peerVoiceLost) _watchPeerVoice(pc);
      _holdCameraRung();
      _scheduleMicHeal(pc);

      // The transport was rebuilt under us, so the frame cryptors are stale.
      // After setLocalDescription, so the new transport exists to bind to.
      if (iceRestarted) await healSframeAfterTransportRebuild();

      _log('[HOLLOW-VOICE] Renegotiation answer created, SDP length=${answer.sdp?.length}');
      _dumpSdp('RENEG-ANSWER-OUT', answer.sdp!);

      // Defer the safety net by a frame so onTrack has a chance to fire and
      // build the renderer; it does nothing once a renderer exists.
      Future.delayed(const Duration(milliseconds: 150), _checkRemoteVideoTrack);

      return _outgoingSdp(answer.sdp!);
    } catch (e) {
      // A failed renegotiation must NOT leave the PC stuck in
      // have-remote-offer: createOffer then errors out forever and this call
      // can never add video in EITHER direction again. Roll back to stable,
      // then rethrow so the caller's retry logic still sees the failure.
      _log('[HOLLOW-VOICE] Renegotiation answer failed: $e — rolling back to stable');
      try {
        await _audioGuard(_pc!).setLocal(RTCSessionDescription('', 'rollback'));
        _log('[HOLLOW-VOICE] Rollback via setLocalDescription succeeded');
      } catch (_) {
        try {
          await _audioGuard(_pc!)
              .setRemote(RTCSessionDescription('', 'rollback'));
          _log('[HOLLOW-VOICE] Rollback via setRemoteDescription succeeded');
        } catch (e2) {
          _log('[HOLLOW-VOICE] Rollback failed (PC may stay wedged): $e2');
        }
      }
      rethrow;
    }
  }

  /// Safety net for when [pc.onTrack] does not fire after a renegotiation:
  /// builds a renderer for the video section the peer sends on, if it has
  /// none ([videoReceiverInUse]; an idle section's track is no camera).
  ///
  /// On Windows/libwebrtc, `replaceTrack()` swapping a null sender track for
  /// a real camera track does NOT fire `onTrack` on the remote peer, even
  /// after a full renegotiation, and the remote would stay audio-only.
  Future<void> _checkRemoteVideoTrack() async {
    final pc = _pc;
    if (pc == null) return;
    // With the addTrack/removeTrack pattern onTrack fires reliably for every
    // fresh video transceiver, so an existing renderer is the right one.
    // Running the safety net anyway would walk pc.getReceivers(), pick up
    // STALE inactive transceivers from previous toggles, and trash the
    // working renderer trying to rebind to a dead track.
    if (_remoteRenderer != null) return;
    try {
      final receiver = await videoReceiverInUse(pc);
      if (receiver != null) await _adoptOrphanRemoteVideoReceiver(receiver);
    } catch (e) {
      _log('[HOLLOW-VOICE] _checkRemoteVideoTrack error: $e');
    }
  }

  /// Per-receiver body of [_checkRemoteVideoTrack]. True when a renderer was
  /// committed, which stops the caller scanning further receivers.
  Future<bool> _adoptOrphanRemoteVideoReceiver(RTCRtpReceiver receiver) async {
    final track = receiver.track;
    if (track == null || track.kind != 'video') return false;
    // Capture the id once: a later null on the native side breaks logging.
    final trackId = track.id;
    if (trackId == null) return false;
    final build = _build;

    _log('[HOLLOW-VOICE] _checkRemoteVideoTrack: found video track '
        '$trackId without renderer — creating manually');

    // Stash old state for post-build dispose; never dispose the old stream
    // BEFORE the new renderer is committed.
    final oldRenderer = _remoteRenderer;
    final oldStream = _remoteStream;
    final oldWasSynthetic = _remoteStreamIsSynthetic;

    // Re-fetch the track: between awaits the native one may be detached.
    final liveTrack = receiver.track;
    if (liveTrack == null) {
      _log('[HOLLOW-VOICE] _checkRemoteVideoTrack: track went away '
          'before addTrack, skipping');
      return false;
    }
    final newStream =
        await createLocalMediaStream('remote-video-$trackId');
    try {
      await newStream.addTrack(liveTrack);
    } catch (e) {
      _log('[HOLLOW-VOICE] _checkRemoteVideoTrack: addTrack failed '
          '($e), disposing partial stream');
      try {
        await newStream.dispose();
      } catch (_) {}
      return false;
    }

    final newRenderer = RTCVideoRenderer();
    await newRenderer.initialize();
    if (build != _build) {
      await _disposeStaleRemoteMedia(newRenderer, newStream, true);
      return false;
    }
    newRenderer.srcObject = newStream;

    _remoteRenderer = newRenderer;
    _remoteStream = newStream;
    _remoteStreamIsSynthetic = true;
    await _bindSframeVideoReceiver(receiver);

    await _disposeStaleRemoteMedia(oldRenderer, oldStream, oldWasSynthetic);

    _log('[HOLLOW-VOICE] _checkRemoteVideoTrack: renderer created for '
        'track=$trackId, stream=${_remoteStream?.id}');

    // Give the renderer a moment to settle before notifying UI.
    await Future.delayed(const Duration(milliseconds: 100));

    final activePeerId = _activePeerId;
    if (activePeerId != null) {
      onRemoteVideoTrack?.call(activePeerId);
    }
    return true;
  }

  /// Silent best-effort dispose of a superseded remote renderer and stream;
  /// failures on this path are expected and stay unlogged.
  Future<void> _disposeStaleRemoteMedia(RTCVideoRenderer? oldRenderer,
      MediaStream? oldStream, bool oldWasSynthetic) async {
    if (oldRenderer != null) {
      try {
        oldRenderer.srcObject = null;
        await oldRenderer.dispose();
      } catch (_) {}
    }
    if (oldStream != null && oldWasSynthetic) {
      try {
        await oldStream.dispose();
      } catch (_) {}
    }
  }

  /// Handle incoming SDP answer (offerer side).
  Future<void> handleAnswer(String sdp) async {
    if (_pc == null) {
      _log('[HOLLOW-VOICE] handleAnswer: no PC, ignoring');
      return;
    }
    _dumpSdp('ANSWER-IN', sdp);
    checkSdpSections(sdp);
    _log('[HOLLOW-VOICE] Setting remote description (answer)');
    final iceRestarted = _noteRemoteIceCredentials(sdp);
    final pc = _pc!;
    _applyingRemote[pc] = (_applyingRemote[pc] ?? 0) + 1;
    try {
      await _audioGuard(pc).setRemote(RTCSessionDescription(sdp, 'answer'));
    } finally {
      _applyingRemote[pc] = (_applyingRemote[pc] ?? 1) - 1;
    }
    _remoteDescriptionSet = true;
    await _flushPendingCandidates();
    _holdCameraRung();
    _scheduleMicHeal(pc);

    // Answering an ICE restart obliges fresh credentials on this side too,
    // so this fires on the offering side as well.
    if (iceRestarted) await healSframeAfterTransportRebuild();

    // Defer the safety net by a frame so onTrack has a chance to fire first.
    Future.delayed(const Duration(milliseconds: 150), _checkRemoteVideoTrack);
  }

  /// Handles an incoming ICE candidate. Candidates are queued until
  /// setRemoteDescription: added before that, libwebrtc rejects them
  /// silently.
  Future<void> handleIceCandidate(String callId, String candidate,
      String? sdpMid, int? sdpMLineIndex) async {
    final iceCandidate = RTCIceCandidate(candidate, sdpMid, sdpMLineIndex);
    CallSetupTrace.markCurrent(CallSetupTrace.kRemoteCand);

    if (!_remoteDescriptionSet || _pc == null) {
      _pendingCandidates.add(callId, iceCandidate);
      return;
    }

    try {
      await _pc!.addCandidate(iceCandidate);
    } catch (e) {
      _log('[HOLLOW-VOICE] Failed to add ICE candidate: $e');
    }
  }

  // Media controls

  /// Sets microphone mute. Idempotent, since the PTT gate calls it on every
  /// key edge. [force] re-applies to the CURRENT capture track even when the
  /// cached flag already agrees.
  ///
  /// The flag describes the track it was last applied to, and a media rebuild
  /// replaces that track: `createOffer` tears media down without clearing
  /// `_isMuted`, so afterwards the flag says "muted" while the freshly
  /// captured track is live and the ordinary early return makes the re-apply
  /// a no-op.
  void setMuted(bool muted, {bool force = false}) {
    if (_localStream == null) return;
    final audioTracks = _localStream!.getAudioTracks();
    if (audioTracks.isEmpty) return;
    if (_isMuted == muted && !force) return;
    _isMuted = muted;
    _applyMic();
    // Freeze the capture processor's dynamic servo while muted: the APM keeps
    // processing real mic input with the track disabled, and adapting to room
    // bleed buries the voice on unmute.
    Helper.setCaptureMuted(_isMuted).catchError((_) {});
    _log('[HOLLOW-VOICE] Mute set: $_isMuted');
    if (!_isMuted) _micTries.restart();
  }

  /// Our track carries sound only unmuted, and never while its sender may send
  /// it unsealed.
  void _applyMic() {
    final stuck = _micStuckOn != null && identical(_micStuckOn, _pc);
    final track = _localStream?.getAudioTracks().firstOrNull;
    if (track != null) track.enabled = !_isMuted && !stuck;
  }

  /// The connection that would not let go of an unsealed microphone.
  RTCPeerConnection? _micStuckOn;

  late final MicSealTries _micTries = MicSealTries(
      again: () => unawaited(_sendMicAgain().catchError((Object e) =>
          _log('[HOLLOW-VOICE] Sending the mic again failed: $e'))),
      rebuild: () => onMediaRebuildWanted?.call(),
      onGiveUp: () {
        _log('[HOLLOW-SECURITY] The mic could not be sealed; it stays off');
        onMicUnsealed?.call();
      });

  /// Our microphone could not be sealed and stays off this call until the
  /// person unmutes ([setMuted] tries again) or the connection is rebuilt.
  void Function()? onMicUnsealed;

  /// Runs [body] once every earlier change of the microphone's sender is done.
  Future<T> _withMic<T>(String what, Future<T> Function() body) {
    final run = _micSwapLock.then((_) => body());
    _micSwapLock = _releasedAfter(run, what);
    return run;
  }

  /// Puts the microphone on a sender of its own, sealed before a description of
  /// ours may let it out; before the key its cryptor drops every frame. False
  /// when it could not be sealed (off [pc] again, and [_micTries] goes on) or
  /// [superseded] took over.
  ///
  /// EVERY microphone sender of a call is made here.
  Future<bool> _sendMic(
          RTCPeerConnection pc, MediaStreamTrack track, MediaStream stream,
          {bool Function()? superseded}) =>
      _whileSealing(pc, () async {
        final sender = await pc.addTrack(track, stream);
        if (superseded?.call() ?? false) {
          // The newer one may have read the call before our sender landed.
          await pc.removeTrack(sender);
          return false;
        }
        return _sealMic(pc, sender, fresh: true);
      });

  /// Seals [sender], which carries the microphone, or takes it off [pc].
  Future<bool> _sealMic(RTCPeerConnection pc, RTCRtpSender sender,
      {bool fresh = false}) async {
    if (!identical(_pc, pc)) return false;
    _micTries.sealing();
    var bind = SframeBind.failed;
    try {
      final fc = await _cryptor();
      final peerId = _activePeerId;
      // A connection on its way out must not take the next one's cryptor.
      if (!identical(_pc, pc)) return false;
      if (peerId != null) {
        bind = await fc.rebindSender(peerId, sender,
            kind: 'audio', fresh: fresh, beforeKey: true);
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] SFrame mic sender bind failed: $e');
    }
    if (!identical(_pc, pc)) return false;
    if (bind != SframeBind.failed) {
      _micTries.stop();
      return true;
    }
    _log('[HOLLOW-SECURITY] The mic could not be sealed; taking it off');
    var off = false;
    try {
      _sectionBook(pc).retired.add(sender.senderId);
      off = await pc.removeTrack(sender);
    } catch (e) {
      _log('[HOLLOW-VOICE] Removing the unsealed mic failed: $e');
    }
    if (!off) {
      // Whatever it still sends is silence. Its track may not be the call's yet.
      _micStuckOn = pc;
      sender.track?.enabled = false;
    }
    if (identical(_pc, pc)) _micTries.failed();
    return false;
  }

  /// The sender carrying the microphone now.
  Future<RTCRtpSender?> _micSender(RTCPeerConnection pc) async =>
      (await pc.getSenders())
          .where((s) => s.track?.kind == 'audio')
          .firstOrNull;

  Future<void> _sendMicAgain() async {
    final sent = await _withMic('retry', () async {
      final pc = _pc;
      final stream = _localStream;
      final track = stream?.getAudioTracks().firstOrNull;
      // Whatever held the lock before may have sealed one.
      if (pc == null || track == null || !_micTries.off) return false;
      if (identical(_micStuckOn, pc)) {
        // A second sender beside it would need the sound the first must not get.
        _micTries.failed();
        return false;
      }
      try {
        // One is there when a step before landed and its answer did not.
        final there = await _micSender(pc);
        return there == null
            ? await _sendMic(pc, track, stream!)
            : await _whileSealing(pc, () => _sealMic(pc, there));
      } catch (e) {
        _log('[HOLLOW-VOICE] Sending the mic again failed: $e');
        if (identical(_pc, pc)) _micTries.failed();
        return false;
      }
    });
    if (sent) onMicResent?.call();
  }

  /// A native step of a microphone switch threw or said no. An old microphone
  /// that stayed goes on; a call left with none is as badly off as after a
  /// failed seal.
  Future<void> _afterFailedSwap(RTCPeerConnection pc) async {
    var sends = false;
    try {
      sends = await _micSender(pc) != null;
    } catch (_) {}
    if (!sends && identical(_pc, pc)) _micTries.failed();
  }

  void toggleMute() => setMuted(!_isMuted);

  @visibleForTesting
  double get debugRemoteVolume => _remoteVolume;

  /// Sets how loud the remote peer is heard: 0.0 silent, 1.0 normal, 2.0
  /// double.
  ///
  /// Covers EVERY audio receiver (the peer decides how many it opens), and
  /// one it opens later starts at this volume too.
  Future<void> setRemoteAudioVolume(double volume) async {
    _remoteVolume = volume;
    final pc = _pc;
    if (pc == null) return;
    final ok = await _audioGuard(pc).refreshVolumes();
    _log('[HOLLOW-VOICE] Remote audio volume set to '
        '${volume.toStringAsFixed(2)}${ok ? '' : ' (not on every voice)'}');
  }

  /// Moves the far side's voices to the Windows entire-screen share
  /// redirect (a child process the share capture excludes), each at the call
  /// volume. Returns the child's pid to exclude, 0 when nothing moved.
  Future<int> startVoiceRedirect() async {
    final pc = _pc;
    if (pc == null) return 0;
    final arm = _redirect.begin();
    final guard = _audioGuard(pc);
    final receivers = await guard.voices();
    // The volume is read after the last await, so a deafen that lands
    // later is the one native keeps.
    final pid = await Helper.voiceRedirectStart([
      for (final r in receivers) (receiver: r, volume: guard.volumeNow(r)),
    ]);
    final held = _redirect.finish(arm, armed: pid != 0);
    // A call that ended meanwhile: the share's own disarm takes it back.
    if (held == null) return pid;
    if (pid == 0) {
      // Native may still hold voices silent for a child it lost; the share
      // falls back to excluding hollow.exe and never stops the redirect.
      await stopVoiceRedirect();
      _log('[HOLLOW-VOICE] Voice redirect not armed');
      return 0;
    }
    final named = {for (final r in receivers) r.receiverId};
    final late = [for (final r in held) if (named.add(r.receiverId)) r];
    if (late.isNotEmpty) {
      await Helper.voiceRedirectStart([
        for (final r in late) (receiver: r, volume: guard.volumeNow(r)),
      ]);
    }
    _log('[HOLLOW-VOICE] Voice redirect armed (${named.length} voice(s) at '
        'volume ${_remoteVolume.toStringAsFixed(2)})');
    return pid;
  }

  /// Ends the share redirect and puts the call volume back on every voice:
  /// the redirect's own restore is not trusted to know deafen.
  Future<void> stopVoiceRedirect() async {
    _redirect.reset();
    await Helper.voiceRedirectStop();
    if (_pc != null) await setRemoteAudioVolume(_remoteVolume);
  }

  /// Turns the camera on or off and returns the new state. The caller says
  /// which the person pressed: "the other way" would be read once the camera is
  /// free, and an off pressed while it ended by itself would open it again.
  /// [withoutBlur] = their own press for no blur in this call.
  ///
  /// Every enable creates a fresh transceiver and every disable removes it:
  /// the receiver-side `replaceTrack` reuse pattern fails silently on
  /// libwebrtc Windows, where the renderer stays bound to a stale muted track
  /// and never recovers when sender RTP resumes. The caller must trigger an
  /// SDP renegotiation after a successful return.
  ///
  /// Serialized so concurrent presses cannot open two V4L2 capturers at once
  /// (see [_videoToggleLock]).
  Future<bool> setVideo(bool on, {bool withoutBlur = false}) async {
    // A call keeps its id until its teardown is through, and what is pressed
    // meanwhile would stay for the next one: a camera, or a picture without blur.
    if (_tearingDown) return false;
    final pressedIn = _activeCallId;
    if (withoutBlur) await _blur.waive();
    return _withCamera(() async =>
        !_tearingDown &&
        _activeCallId == pressedIn &&
        await _setVideoLocked(on));
  }

  @visibleForTesting
  Future<bool> toggleVideo() => setVideo(!_isVideoEnabled);

  /// While [away] no camera opens, and one that runs or is being opened is
  /// closed (R-ME-30). True when a camera went off the connection: the caller
  /// MUST renegotiate. A return that comes first leaves the camera running.
  Future<bool> setAway(bool away) async {
    _away = away;
    if (!away) return false;
    return _withCamera(() async {
      if (!_away || !_isVideoEnabled) return false;
      await _turnCameraOff();
      return true;
    });
  }

  /// Runs [body] once every earlier use of the camera is done.
  Future<T> _withCamera<T>(Future<T> Function() body) async {
    final prev = _videoToggleLock;
    final completer = Completer<void>();
    _videoToggleLock = completer.future;
    try {
      try {
        await prev;
      } catch (_) {}
      return await body();
    } finally {
      completer.complete();
    }
  }

  Future<bool> _setVideoLocked(bool on) async {
    if (_pc == null) return false;
    if (on == _isVideoEnabled) return on;
    final build = _build;

    // LINUX: the prebuilt V4L2 capturer's StopCapture() does NOT join its
    // CaptureThread, so any close-then-reopen of /dev/video* races the
    // RaceChecker and ABORTS the process, and a timed settle proved
    // insufficient on real hardware. So the device is opened ONCE on the
    // first enable and toggled purely via `track.enabled`, torn down at
    // endCall where nothing reopens. The tradeoff is a camera LED that may
    // stay lit while "off"; Windows and macOS keep addTrack/removeTrack.
    if (!on) {
      await _turnCameraOff();
      return false;
    }
    if (CameraLane.deviceStaysOpen &&
        _localVideoStream?.getVideoTracks().isNotEmpty == true) {
      return _resumeCamera(build);
    }
    return _turnCameraOn(build);
  }

  /// Camera off. On Linux the device, its sender and the m-line stay.
  Future<void> _turnCameraOff() async {
    if (CameraLane.deviceStaysOpen) {
      _localVideoStream?.getVideoTracks().firstOrNull?.enabled = false;
      _blur.running = false;
    } else {
      final pc = _pc;
      if (pc != null) await _takeCameraOff(pc);
      // Turns off the camera light, and before the cryptor goes: a sender that
      // would not let go of its track still sends.
      final stream = _localVideoStream;
      _localVideoStream = null;
      if (stream != null) await _stopTracksAndDispose(stream);
      _camera.closed();
      final peerId = _activePeerId;
      try {
        if (peerId != null) {
          await _frameCryptor?.disableSender(peerId, kind: 'video');
        }
      } catch (e) {
        _log('[HOLLOW-VOICE] Dropping the camera cryptor failed: $e');
      }
    }

    // No frozen last frame in the self-preview.
    final preview = _localRenderer;
    _localRenderer = null;
    if (preview != null) {
      preview.srcObject = null;
      await preview.dispose();
    }

    _isVideoEnabled = false;
    _log('[HOLLOW-VOICE] Video disabled');
  }

  /// Takes the camera off its sender. removeTrack, not replaceTrack(null): the
  /// section goes send-free at the next renegotiation, which the remote reads
  /// as "no more video", and that offer judges and stops it like a retired
  /// mic's (a sender that once sent is never reused, so each toggle would
  /// leave one more for good).
  Future<void> _takeCameraOff(RTCPeerConnection pc) async {
    MediaStreamTrack? on;
    try {
      for (final s in await pc.getSenders()) {
        if (s.track?.kind != 'video') continue;
        on = s.track;
        _sectionBook(pc).retired.add(s.senderId);
        await pc.removeTrack(s);
        _log('[HOLLOW-VOICE] Removed the video sender');
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] Removing the video sender failed: $e');
      // Whatever it still sends is black.
      on?.enabled = false;
    }
  }

  /// Camera on with a fresh capture. False when it fails, no camera is
  /// available or it could not be sealed.
  Future<bool> _turnCameraOn(int build) async {
    _log('[HOLLOW-VOICE] Capturing camera for video enable');
    try {
      // Clean up any stream leaked by a previous failed enable.
      final leaked = _localVideoStream;
      _localVideoStream = null;
      if (leaked != null) await _stopTracksAndDispose(leaked);

      if (!await _openChosenCamera(build)) return false;
      final stream = _localVideoStream!;
      final sent = await _sendCamera(_pc!, stream);
      _checkBuild(build);
      if (!sent) {
        if (CameraLane.deviceStaysOpen) {
          stream.getVideoTracks().first.enabled = false;
          _blur.running = false;
        } else {
          _localVideoStream = null;
          _camera.closed();
          await _stopTracksAndDispose(stream);
        }
        return false;
      }
      await _startCameraLadder();
      _checkBuild(build);
      _isVideoEnabled = true;
      await _initLocalRenderer(build);
      _log('[HOLLOW-VOICE] Video enabled, camera active');
      _scheduleVideoStatsProbes('send');
      return true;
    } catch (e) {
      _log('[HOLLOW-VOICE] Failed to capture camera: $e');
      return false;
    }
  }

  /// Linux: the device is still open from an earlier enable this call.
  Future<bool> _resumeCamera(int build) async {
    try {
      final stream = _localVideoStream!;
      if (!await _blur.confirm()) return false;
      _checkBuild(build);
      final senders = await _pc!.getSenders();
      final sealed = senders.any((s) => s.track?.kind == 'video')
          ? await _sealCamera()
          : await _sendCamera(_pc!, stream);
      if (!sealed) return false;
      stream.getVideoTracks().first.enabled = true;
      _blur.running = true;
      await _startCameraLadder();
      _checkBuild(build);
      _isVideoEnabled = true;
      await _initLocalRenderer(build);
      _log('[HOLLOW-VOICE] Video resumed (Linux: reused open device)');
      _scheduleVideoStatsProbes('send');
      return true;
    } catch (e) {
      _log('[HOLLOW-VOICE] Failed to resume the camera: $e');
      return false;
    }
  }

  /// Opens the preferred camera in the chosen mode, or as calls always did
  /// when it will not have that. False when there is none.
  Future<bool> _openChosenCamera(int build) async {
    await _camera.refresh(cameraModeFor);
    _checkBuild(build);
    final device = preferredCameraDeviceId;
    final target = _camera.modeToOpen(_cameraKey(device));
    final opened = await _openCamera(
        build, device, [target, const CameraMode(CameraResolution.p480)],
        refusal: CameraBlurProblem.notStarted);
    if (opened == null) {
      _log('[HOLLOW-VOICE] No camera available');
      return false;
    }
    _adoptCamera(opened, device, asked: target);
    return true;
  }

  /// What [CameraLane] knows a camera by.
  String _cameraKey(String? deviceId) =>
      deviceId ?? (_useFrontCamera ? 'front' : 'back');

  /// Opens the camera in the first of [modes] it takes; null when it takes
  /// none. EVERY camera capture of a call goes through here. [refusal] = what a
  /// camera that will not blur means for the person here.
  Future<OpenedCamera?> _openCamera(
      int build, String? deviceId, List<CameraMode> modes,
      {required CameraBlurProblem refusal}) async {
    await _blur.refresh(cameraBlurFor,
        starting: refusal == CameraBlurProblem.notStarted);
    _checkBuild(build);
    _blur.wanted ? _camera.blurStarts() : _camera.blurOff();
    final (camera: opened, :noBlur) = await openCameraCapture(
      blur: _blur,
      modes: modes,
      deviceId: deviceId,
      front: _useFrontCamera,
      maxFps: _camera.captureFps,
      current: () => build == _build && !_away,
      log: (line) => _log('[HOLLOW-VOICE] $line'),
    );
    if (build != _build && opened != null) {
      await closeCameraCapture(_blur, opened.stream);
    }
    _checkBuild(build);
    if (noBlur) _blur.refused(refusal);
    return opened;
  }

  void _adoptCamera(OpenedCamera opened, String? deviceId,
      {required CameraMode asked}) {
    _localVideoStream = opened.stream;
    _blur.running = true;
    _flipped = false;
    _capturedCameraDeviceId = deviceId;
    _camera.opened(opened.mode, _cameraKey(deviceId),
        lines: cameraLinesOf(opened.stream.getVideoTracks().first),
        refused: opened.mode == asked ? null : asked,
        fps: opened.fps);
  }

  /// Puts the camera on a sender of its own (a fresh transceiver with a fresh
  /// ssrc, so the remote gets a new onTrack event), sealed and VP8 only, all
  /// before the renegotiation that lets its first frame out. False when it
  /// could not be sealed: it is off the connection again.
  ///
  /// EVERY camera sender of a call is made here, under [_withCamera].
  Future<bool> _sendCamera(RTCPeerConnection pc, MediaStream stream) async {
    final track = stream.getVideoTracks().first;
    final sealed = await _whileSealing(pc, () async {
      await pc.addTrack(track, stream);
      return _sealCamera(fresh: true);
    });
    if (!sealed) return false;
    // Desktop builds otherwise advertise H.265/AV1 payload types that break
    // the iOS answerer, and Apple's H.264 profile does not decode on Windows.
    if (track.id != null) await _constrainCameraCodecs(track.id!);
    return true;
  }

  /// Seals the camera's current sender, or takes the camera off it: a camera
  /// is never sent in clear, not even for want of a key.
  Future<bool> _sealCamera({bool fresh = false}) async {
    if (await _bindSframeVideoSender(fresh: fresh)) return true;
    _log('[HOLLOW-SECURITY] The camera could not be sealed; taking it off');
    final pc = _pc;
    if (pc != null) await _takeCameraOff(pc);
    return false;
  }

  /// A new sender begins at the start rung. Best-effort before it is
  /// negotiated ([_holdCameraRung] follows).
  Future<void> _startCameraLadder() async {
    final ladder = cameraLadderNow;
    _videoRung = cameraStartRung(ladder);
    onCameraLadder?.call(ladder, started: true);
    await applyVideoRung(_videoRung);
  }

  /// Holds the camera to its rung again once a negotiation settled: what was
  /// set before that never reached native, and an unheld 1080p sender takes
  /// the uplink from the voice.
  void _holdCameraRung() {
    if (_isVideoEnabled) unawaited(applyVideoRung(_videoRung));
  }

  /// The saved mode changed. A smaller one is a smaller ladder at once; a
  /// bigger one than the camera runs in opens it again, except on Linux,
  /// where it waits for the next call.
  Future<void> setCameraMode(CameraMode mode) async {
    _camera.choose(mode);
    if (_isVideoEnabled) onCameraLadder?.call(cameraLadderNow, started: false);
    if (CameraLane.deviceStaysOpen) return;
    // Behind the lock: a camera still turning on was asked for in the old mode.
    await _withCamera(_reopenCamera);
  }

  /// The person switched the blur, camera on or off; not [pressed] = only the
  /// saved choice was read, which never turns it off. In force when this
  /// returns, or the camera is on its way off. Not behind the camera's lock:
  /// that may wait for a sender, and the room would show meanwhile.
  Future<void> setCameraBlur(bool on, {bool pressed = true}) async {
    await (pressed ? _blur.choose(on) : _blur.loaded(on));
    if (_blur.wanted || _camera.blurOff() == CameraAdvice.none) return;
    if (_isVideoEnabled) onCameraLadder?.call(cameraLadderNow, started: false);
    _slowOrFreeCamera();
  }

  /// Behind the lock, so a camera being opened right now is judged as well.
  void _slowOrFreeCamera() {
    if (CameraLane.deviceStaysOpen) return;
    unawaited(_withCamera(_reopenCamera).catchError((Object e) =>
        _log('[HOLLOW-VOICE] Another frame rate for the blur: $e')));
  }

  /// True when something is done about the filter's speed.
  bool _takeBlurAdvice(CameraAdvice advice) {
    if (advice == CameraAdvice.none || !_isVideoEnabled) return false;
    onCameraLadder?.call(cameraLadderNow, started: false);
    if (advice == CameraAdvice.reopen) _slowOrFreeCamera();
    return true;
  }

  /// Whether an offer made now would be the only one under way; a connection
  /// that never negotiated has no state yet.
  bool get negotiationSettled {
    final now = _pc?.signalingState;
    return now == null || now == RTCSignalingState.RTCSignalingStateStable;
  }

  /// What the link watch read about our camera.
  Future<void> noteCameraReading(CameraReading reading) async {
    if (!_isVideoEnabled) return;
    final advice = _camera.note('call', reading, {'call': _videoRung});
    if (advice == CameraAdvice.none) return;
    onCameraLadder?.call(cameraLadderNow, started: false);
    if (advice == CameraAdvice.reopen && !CameraLane.deviceStaysOpen) {
      await _withCamera(_reopenCamera);
    }
  }

  /// Opens the running camera again in the mode it should have, back in the
  /// old one when it refuses, off when it takes neither.
  Future<void> _reopenCamera() async {
    final pc = _pc;
    final old = _localVideoStream;
    final before = _camera.openedMode;
    if (pc == null || !_isVideoEnabled || old == null || before == null ||
        !_camera.needsReopen) {
      return;
    }
    final build = _build;
    final device = _flipped ? null : _capturedCameraDeviceId;
    final target = _camera.modeToOpen(_cameraKey(device));
    _log('[HOLLOW-VOICE] Opening the camera again: $before to $target');
    // One camera cannot run in two modes, and native keeps a capture alive
    // while a sender or a renderer holds its track.
    _localVideoStream = null;
    _localRenderer?.srcObject = null;
    await _takeCameraOff(pc);
    try {
      await _stopTracksAndDispose(old);
    } catch (_) {}
    var sent = false;
    try {
      _checkBuild(build);
      final opened = await _openCamera(build, device, [target, before],
          refusal: CameraBlurProblem.stopped);
      if (opened != null) {
        _adoptCamera(opened, device, asked: target);
        sent = await _sendCamera(pc, opened.stream);
        _checkBuild(build);
      }
      if (sent) {
        await _startCameraLadder();
        _checkBuild(build);
        _localRenderer?.srcObject = opened!.stream;
      }
    } on MediaSuperseded {
      return;
    } catch (e) {
      _log('[HOLLOW-VOICE] Opening the camera again failed: $e');
      sent = false;
    }
    if (build != _build) return;
    if (sent) {
      onCameraChange?.call(CameraChange.reopened);
    } else {
      await _loseCamera();
    }
  }

  /// The camera with this track id does not blur any more: off, unless another
  /// one took its place while this waited for the lock.
  Future<void> _endFailedCamera(String id) async {
    final failure = _blur.failureOf(id);
    if (!_isVideoEnabled || failure == null) return;
    onCameraBlurProblem?.call(failure);
    await _loseCamera();
  }

  /// The camera cannot go on: off, and the call owner is told.
  Future<void> _loseCamera() async {
    if (!_isVideoEnabled) return;
    _log('[HOLLOW-VOICE] The camera is off: it did not open or seal');
    final pc = _pc;
    if (pc != null) await _takeCameraOff(pc);
    await _turnCameraOff();
    onCameraChange?.call(CameraChange.lost);
  }

  /// Stops every track on [stream], then disposes it. Callers wrap this in
  /// their own try/catch where failures must be swallowed or logged.
  Future<void> _stopTracksAndDispose(MediaStream stream) async {
    _blur.released(stream);
    final camera = stream.getVideoTracks().isNotEmpty;
    for (final t in stream.getTracks()) {
      await t.stop();
    }
    await stream.dispose();
    if (camera) noteCameraClosed();
  }

  /// Local camera facing (true = front); the UI mirrors only the front one.
  bool get useFrontCamera => _useFrontCamera;

  /// Switches front/back camera and returns the new facing from the NATIVE
  /// side: with more than two cameras a blind toggle drifts out of sync.
  Future<bool> switchCamera() => _withCamera(() async {
        final track = _localVideoStream?.getVideoTracks().firstOrNull;
        if (!_isVideoEnabled || track == null) return _useFrontCamera;
        _useFrontCamera =
            await _blur.flipping(() => Helper.switchCamera(track));
        _log('[HOLLOW-VOICE] Camera switched, front=$_useFrontCamera');
        if (_camera.openedMode != null) {
          _flipped = true;
          _camera.flipped(_cameraKey(null));
          onCameraLadder?.call(cameraLadderNow, started: false);
        }
        return _useFrontCamera;
      });

  // Live device switching (Settings picker changed mid-call)

  /// Device id the live audio stream was captured from; dedup guard against
  /// duplicate provider listeners firing the same switch twice.
  String? _capturedAudioInputDeviceId;
  /// Device id the live camera stream was actually captured from.
  String? _capturedCameraDeviceId;

  /// Live mid-call microphone switch: captures from [deviceId], swaps the
  /// PC's audio sender via removeTrack + addTrack (NEVER replaceTrack, which
  /// fails silently on Windows libwebrtc), re-binds SFrame, releases the old
  /// mic. True when a swap happened, and the caller MUST then send a
  /// renegotiation offer.
  Future<bool> setAudioInputDevice(String? deviceId) async {
    preferredAudioInputDeviceId = deviceId;
    if (_pc == null || _localStream == null) return false; // next call uses it
    if (_capturedAudioInputDeviceId == deviceId) return false; // already live
    return _recaptureMic(deviceId);
  }

  /// Re-captures run one at a time: two interleaved swaps each found the old
  /// sender and the call kept two live mic senders (#176).
  Future<void> _micSwapLock = Future<void>.value();

  /// Shared live mic re-capture, for a device switch OR an NS-constraint
  /// flip. Same renegotiation contract as [setAudioInputDevice].
  Future<bool> _recaptureMic(String? deviceId) {
    final seq = ++_micSwapsQueued;
    return _withMic('re-capture', () => _recaptureMicNow(deviceId, seq));
  }

  /// Re-captures queued, and the newest that began: one that answers after
  /// the lock bound freed the lock must not undo a newer one.
  int _micSwapsQueued = 0;
  int _micSwapRunning = 0;

  Future<bool> _recaptureMicNow(String? deviceId, int seq) async {
    _micSwapRunning = seq;
    bool superseded() => _micSwapRunning != seq;
    Future<void> release(MediaStream stream) async {
      try {
        for (final t in stream.getAudioTracks()) {
          await t.stop();
        }
        await stream.dispose();
      } catch (_) {}
    }

    // The call may have ended while this waited its turn.
    final pc = _pc;
    if (pc == null || _localStream == null) return false;
    // Capture the NEW mic first — if it fails, keep the old one working.
    final newStream = await _captureSwitchMicStream(deviceId);
    if (newStream == null) return false;
    // The call ended (or another began) during the capture, or a newer
    // re-capture began (the lock bound freed the lock).
    if (!identical(_pc, pc) || _localStream == null || superseded()) {
      _log('[HOLLOW-VOICE] Mic switch: the call changed or a newer switch '
          'began during the capture, releasing the new mic');
      await release(newStream);
      return false;
    }
    final newTrack = newStream.getAudioTracks().first;
    newTrack.enabled = !_isMuted; // preserve mute state across the swap

    if (!await _swapAudioSender(newTrack, newStream, superseded)) return false;

    final oldStream = _localStream;
    _localStream = newStream;
    _applyMic();
    _capturedAudioInputDeviceId = deviceId;

    // Re-assert the capture chain (process-global, but defensive).
    try {
      await VoiceChainNative.apply(voiceChain);
      await InputGate.reapply();
    } catch (_) {}

    if (oldStream != null) {
      try {
        for (final t in oldStream.getAudioTracks()) {
          await t.stop();
        }
        await oldStream.dispose();
      } catch (_) {}
    }
    _log('[HOLLOW-VOICE] Mic switched live to ${deviceId ?? "default"}');
    return true;
  }

  /// Captures a fresh mic stream for a live device switch. Null, after
  /// cleanup, when getUserMedia fails or yields no audio track, so the caller
  /// keeps the old mic working.
  Future<MediaStream?> _captureSwitchMicStream(String? deviceId) async {
    final audioConstraints = <String, dynamic>{
      'echoCancellation': true,
      // WebRTC NS off while the chain suppresses (unless fallback re-armed).
      'noiseSuppression': _wantWebrtcNs,
      'googNoiseSuppression': _wantWebrtcNs,
      // AGC stays OFF — see _captureLocalAudio.
      'autoGainControl': false,
      'googAutoGainControl': false,
    };
    if (deviceId != null) {
      audioConstraints['optional'] = [
        {'sourceId': deviceId}
      ];
    }
    MediaStream newStream;
    try {
      newStream = await navigator.mediaDevices
          .getUserMedia({'audio': audioConstraints, 'video': false});
    } catch (e) {
      _log('[HOLLOW-VOICE] Mic switch: getUserMedia failed: $e');
      return null;
    }
    if (newStream.getAudioTracks().isEmpty) {
      await newStream.dispose();
      return null;
    }
    return newStream;
  }

  /// Swaps the PC's audio sender to [newTrack] via removeTrack + addTrack;
  /// NEVER replaceTrack, which fails silently on Windows libwebrtc. True also
  /// when the new one could not be sealed: the old one is gone, and the peer
  /// must hear so. On failure, or once [superseded] (checked after every native
  /// step, which the newer swap's steps queue behind), the new capture is
  /// released and false is returned.
  Future<bool> _swapAudioSender(MediaStreamTrack newTrack,
      MediaStream newStream, bool Function() superseded) async {
    Future<bool> release() async {
      try {
        await newTrack.stop();
        await newStream.dispose();
      } catch (_) {}
      return false;
    }

    final pc = _pc!;
    try {
      final senders = await pc.getSenders();
      if (superseded()) return await release();
      for (final s in senders) {
        if (s.track?.kind == 'audio') {
          // Judged and stopped at the caller's offer (mic_swap.dart).
          _sectionBook(pc).retired.add(s.senderId);
          // Still sending, it would lose its cryptor to the new one.
          if (!await pc.removeTrack(s)) throw StateError('the old mic stays');
          _micStuckOn = null;
          break;
        }
      }
      if (superseded()) return await release();
      await _sendMic(pc, newTrack, newStream, superseded: superseded);
      if (superseded()) return await release();
      return true;
    } catch (e) {
      _log('[HOLLOW-VOICE] Mic switch: sender swap failed: $e');
      if (!superseded()) await _afterFailedSwap(pc);
      return release();
    }
  }

  /// Live mid-call camera device switch. NO-OP on Linux, where the V4L2
  /// device must never be closed mid-call, so the new device applies on the
  /// next call. True when a swap happened, and the caller MUST then send a
  /// renegotiation offer.
  Future<bool> setCameraDevice(String? deviceId) async {
    preferredCameraDeviceId = deviceId;
    if (CameraLane.deviceStaysOpen) return false;
    return _withCamera(() => _switchCameraDeviceLocked(deviceId));
  }

  /// Body of [setCameraDevice], run under [_videoToggleLock].
  Future<bool> _switchCameraDeviceLocked(String? deviceId) async {
    if (_pc == null || !_isVideoEnabled) return false; // next enable uses it
    if (_capturedCameraDeviceId == deviceId) return false;
    final build = _build;

    // Capture the NEW camera first — on failure keep the old one.
    final CameraMode target;
    final OpenedCamera? opened;
    try {
      await _camera.refresh(cameraModeFor);
      _checkBuild(build);
      target = _camera.modeToOpen(_cameraKey(deviceId));
      opened = await _openCamera(build, deviceId, [target],
          refusal: CameraBlurProblem.kept);
    } on MediaSuperseded {
      return false;
    }
    if (opened == null) return false;

    // removeTrack + addTrack, never replaceTrack (see [setVideo]).
    var sent = false;
    try {
      await _takeCameraOff(_pc!);
      sent = await _sendCamera(_pc!, opened.stream);
    } catch (e) {
      _log('[HOLLOW-VOICE] Camera switch: sender swap failed: $e');
    }
    if (!sent || build != _build) {
      try {
        await _stopTracksAndDispose(opened.stream);
      } catch (_) {}
      if (build == _build) await _loseCamera();
      return false;
    }

    final oldStream = _localVideoStream;
    _adoptCamera(opened, deviceId, asked: target);

    try {
      await _startCameraLadder();
      _checkBuild(build);
      await _initLocalRenderer(build);
    } on MediaSuperseded {
      // The new camera went with its call; the old one is still ours to free.
    }

    if (oldStream != null) {
      try {
        await _stopTracksAndDispose(oldStream);
      } catch (_) {}
    }
    if (build != _build) return false;
    _log('[HOLLOW-VOICE] Camera switched live to ${deviceId ?? "default"}');
    return true;
  }

  /// Live audio output (speaker) switch. selectAudioOutput is process-global
  /// on desktop, so this applies to the call immediately.
  Future<void> setAudioOutputDevice(String? deviceId) async {
    preferredAudioOutputDeviceId = deviceId;
    if (deviceId == null) return; // system default — applies on next call
    try {
      await Helper.selectAudioOutput(deviceId);
      _log('[HOLLOW-VOICE] Audio output switched live to $deviceId');
    } catch (e) {
      _log('[HOLLOW-VOICE] Audio output switch failed: $e');
    }
    // Defensive capture revive: after a mid-call output switch the REMOTE
    // side stopped hearing this machine's mic, the ADM's playout restart
    // apparently taking the capture stream with it on Windows. Re-asserting
    // the recording device forces a Stop/Init/Start cycle, harmless when
    // capture is healthy. Only possible with a concrete input device: the
    // ADM cannot re-assert "system default".
    if (_localStream != null) {
      final inputId = _capturedAudioInputDeviceId;
      if (inputId != null) {
        try {
          await Helper.selectAudioInput(inputId);
          _log('[HOLLOW-VOICE] Re-asserted audio input after output switch');
        } catch (e) {
          _log('[HOLLOW-VOICE] Input re-assert failed: $e');
        }
      } else {
        _log('[HOLLOW-VOICE] Output switched with default input — '
            'no capture re-assert possible');
      }
    }
  }

  void startVad() {
    _vadTimer?.cancel();
    _vadTimer = Timer.periodic(pollInterval, (_) {
      _pollVad();
    });
  }

  /// Faster while an OBS page streams; a running poll restarts on the new beat.
  void setPollInterval(Duration interval) {
    if (interval == pollInterval) return;
    pollInterval = interval;
    if (_vadTimer != null) startVad();
  }

  void stopVad() {
    _vadTimer?.cancel();
    _vadTimer = null;
    _prevEnergy.clear();
    _localSpeakingDetector.reset();
    onLevels?.call(0.0, 0.0);
    if (_localSpeaking || _remoteSpeaking) {
      _localSpeaking = false;
      _remoteSpeaking = false;
      onSpeakingChanged?.call(false, false);
    }
  }

  /// One-shot diagnostic (issue #37): the LOCAL speaking indicator never lit
  /// on Windows even with a peer connected, which points at getStats not
  /// carrying an outgoing audio level there. Logged once per call so one test
  /// run settles what is available instead of another round of inference.
  bool _vadStatsLogged = false;

  /// Our own speaking state, from the native capture meter (issue #37).
  final _localSpeakingDetector =
      LocalSpeakingDetector(read: CaptureChainDelay.readCaptureLevel);

  void _logVadStatsOnce(List<StatsReport> stats) {
    if (_vadStatsLogged) return;
    _vadStatsLogged = true;
    final lines = <String>[];
    for (final report in stats) {
      if (report.values['kind'] != 'audio') continue;
      if (report.type != 'media-source' &&
          report.type != 'outbound-rtp' &&
          report.type != 'inbound-rtp') {
        continue;
      }
      lines.add('${report.type}: audioLevel=${report.values['audioLevel']} '
          'totalAudioEnergy=${report.values['totalAudioEnergy']} '
          'keys=${report.values.keys.join(",")}');
    }
    _log('[HOLLOW-VAD-DIAG] '
        '${lines.isEmpty ? "no audio reports" : lines.join(" | ")}');
  }

  /// A poll in flight: a beat that lands meanwhile is skipped, never queued.
  bool _vadInFlight = false;

  @visibleForTesting
  Future<void> debugPollVad() => _pollVad();

  Future<void> _pollVad() async {
    if (_vadInFlight) return;
    _vadInFlight = true;
    try {
      // Bounded: a getStats that never answers must not freeze speaking state.
      await _pollVadOnce().timeout(const Duration(seconds: 3), onTimeout: () {});
    } finally {
      _vadInFlight = false;
    }
  }

  Future<void> _pollVadOnce() async {
    if (_pc == null) return;
    bool newRemote = false;

    // LOCAL: the native capture meter, never getStats. See
    // [LocalSpeakingDetector] for why. Muting is handled inside it.
    bool newLocal = await _localSpeakingDetector.poll(muted: _isMuted);
    var remoteLevel = 0.0;

    try {
      final stats = await _pc!.getStats();
      _logVadStatsOnce(stats);
      for (final report in stats) {
        // REMOTE: inbound-rtp genuinely carries audioLevel everywhere.
        if (report.type == 'inbound-rtp' &&
            report.values['kind'] == 'audio') {
          newRemote = _detectSpeech(report.values, 'in-remote');
          remoteLevel =
              levelFromAudioLevel(report.values['audioLevel'] as num?);
        }
        // Fallback for a plugin build without the capture meter: the old
        // getStats guess beats an indicator that never lights.
        if (!_localSpeakingDetector.hasMeter &&
            !newLocal &&
            !_isMuted &&
            (report.type == 'media-source' || report.type == 'outbound-rtp') &&
            report.values['kind'] == 'audio') {
          newLocal = _detectSpeech(report.values, 'out-local');
        }
      }
    } catch (_) {}

    if (_isMuted) newLocal = false;

    // A poll that outlived its call reports nothing: stopVad already zeroed.
    if (_pc != null) {
      onLevels?.call(
          _isMuted ? 0.0 : levelFromDb(_localSpeakingDetector.levelDb),
          remoteLevel);
    }

    if (newLocal != _localSpeaking || newRemote != _remoteSpeaking) {
      _localSpeaking = newLocal;
      _remoteSpeaking = newRemote;
      onSpeakingChanged?.call(_localSpeaking, _remoteSpeaking);
    }
  }

  bool _detectSpeech(Map<dynamic, dynamic> values, String key) {
    final level = (values['audioLevel'] as num?)?.toDouble();
    if (level != null) return level > 0.01;

    final energy =
        (values['totalAudioEnergy'] as num?)?.toDouble() ?? 0.0;
    final prev = _prevEnergy[key] ?? 0.0;
    _prevEnergy[key] = energy;
    final delta = energy - prev;
    return delta > 0.0001;
  }

  /// Tears down ALL media of the current session: local streams, renderers,
  /// the remote stream, the PeerConnection and the SFrame cryptor. Every
  /// disposal is individually guarded, since a stranded PC leaks its whole
  /// libwebrtc thread-set. Also run at the START of
  /// [createOffer]/[handleOffer], so a re-entrant call cannot orphan the
  /// prior session's streams.
  ///
  /// [keepCandidatesForCallId] survives the teardown: the peer may already
  /// have trickled candidates for the call being set up.
  Future<void> _teardownMedia({String? keepCandidatesForCallId}) async {
    final build = _build;
    _micTries.pause();
    // From here on a candidate is for the next connection: the one going away
    // would swallow it, and the peer sends each one once.
    _remoteDescriptionSet = false;
    for (final step in [
      _teardownLocalStreams,
      _teardownRenderersAndRemoteStream,
      _teardownPeerConnection,
      _teardownFrameCryptor,
    ]) {
      await step();
      // What is left is the newer build's, or already in its teardown.
      if (build != _build) return;
    }

    _discardPendingCandidates('teardown',
        keepCallId: keepCandidatesForCallId);
    _isVideoEnabled = false;
    _remoteDescriptionSet = false;
  }

  /// Stops and disposes the local mic and camera streams, each individually
  /// guarded so one failure cannot strand the other. Both leave their fields
  /// before the first await: a newer build may fill them meanwhile.
  Future<void> _teardownLocalStreams() async {
    final audio = _localStream;
    final video = _localVideoStream;
    _localStream = null;
    _localVideoStream = null;
    _camera.closed();
    for (final stream in [?audio, ?video]) {
      try {
        await _stopTracksAndDispose(stream);
      } catch (e) {
        _log('[HOLLOW-VOICE] local stream dispose failed (ignored): $e');
      }
    }
  }

  /// Disposes both renderers (nulled BEFORE awaiting, so a Linux "texture not
  /// found!" throw leaves nothing half-disposed), then the remote stream, but
  /// only if we synthesized it: libwebrtc owns the event-provided ones.
  Future<void> _teardownRenderersAndRemoteStream() async {
    final localRenderer = _localRenderer;
    _localRenderer = null;
    if (localRenderer != null) {
      try {
        localRenderer.srcObject = null;
        await localRenderer.dispose();
      } catch (e) {
        _log('[HOLLOW-VOICE] local renderer dispose failed (ignored): $e');
      }
    }
    final remoteRenderer = _remoteRenderer;
    _remoteRenderer = null;
    if (remoteRenderer != null) {
      try {
        remoteRenderer.srcObject = null;
        await remoteRenderer.dispose();
      } catch (e) {
        _log('[HOLLOW-VOICE] remote renderer dispose failed (ignored): $e');
      }
    }
    final remoteStream = _remoteStream;
    final remoteSynthetic = _remoteStreamIsSynthetic;
    _remoteStream = null;
    _remoteStreamIsSynthetic = false;
    if (remoteStream != null && remoteSynthetic) {
      try {
        await remoteStream.dispose();
      } catch (e) {
        _log('[HOLLOW-VOICE] remote stream dispose failed (ignored): $e');
      }
    }
  }

  /// Closes the dedicated voice peer connection. close() and dispose() get
  /// SEPARATE guards, so a close() throw cannot skip the thread-set-freeing
  /// dispose().
  Future<void> _teardownPeerConnection() async {
    final pc = _pc;
    _pc = null;
    if (pc != null) await _closePeerConnection(pc);
  }

  Future<void> _closePeerConnection(RTCPeerConnection pc) async {
    _audioGuards[pc]?.close();
    try {
      await pc.close();
    } catch (e) {
      _log('[HOLLOW-VOICE] pc close failed (ignored): $e');
    }
    try {
      await pc.dispose();
    } catch (e) {
      _log('[HOLLOW-VOICE] pc dispose failed (ignored): $e');
    }
  }

  Future<void> _teardownFrameCryptor() async {
    try {
      await _frameCryptor?.dispose();
    } catch (e) {
      _log('[HOLLOW-VOICE] frame cryptor dispose failed (ignored): $e');
    }
    _frameCryptor = null;
    _cryptorReady = null;
    _lastSframeHealPing = null;
  }

  /// [endCall] for a call that goes on: the peer rebuilds its side, and the
  /// candidates it sends right behind that request are kept for its offer.
  Future<void> endForRebuild(String callId) {
    _rebuildCallId = callId;
    return endCall();
  }

  String? _rebuildCallId;

  Future<void> endCall() async {
    final keep = _rebuildCallId;
    _rebuildCallId = null;
    if (keep == null) {
      _camera.callEnded();
      _blur.ended();
      _micTries.stop();
    }
    _log('[HOLLOW-VOICE] Ending call with $_activePeerId');
    _peerVoiceWatch?.cancel();
    _peerVoiceWatch = null;
    _micHeals.clear();
    // Our own `pc.close()` is about to report `closed`; the policy owner reads
    // that as the remote end going away.
    _tearingDown = true;
    stopVad();

    final build = ++_build;
    await _teardownMedia(keepCandidatesForCallId: keep);
    if (build != _build) return;

    _activePeerId = null;
    _activeCallId = null;
    _isMuted = false;
    _remoteVolume = 1.0;
    _redirect.reset();
    Helper.setCaptureMuted(false).catchError((_) {});
    _useFrontCamera = true;
    _flipped = false;
  }

  /// Per connection: the mic sections re-captures retired and stopped.
  final Expando<RetiredSections> _retiredSections = Expando('micSections');
  RetiredSections _sectionBook(RTCPeerConnection pc) =>
      _retiredSections[pc] ??= RetiredSections();

  /// Per connection: remote descriptions being applied.
  final Expando<int> _applyingRemote = Expando('applyingRemote');

  bool _settled(RTCPeerConnection pc) =>
      identical(_pc, pc) &&
      pc.signalingState == RTCSignalingState.RTCSignalingStateStable &&
      (_applyingRemote[pc] ?? 0) == 0;

  /// The call owner renegotiates, as after a device switch: the mic or camera
  /// went back on a fresh sender after the peer stopped the section it rode,
  /// or a re-offer step answered too late to be sent.
  void Function()? onMicResent;

  /// The media session wants a rebuild the peer's input called for (its
  /// voice rode a section we stopped and it never offered again, or a mic
  /// heal over budget); the call owner spaces these out.
  void Function()? onMediaRebuildWanted;

  final RebuildBackoff _micHeals =
      RebuildBackoff(first: const Duration(seconds: 5));
  Timer? _peerVoiceWatch;
  @visibleForTesting
  static Duration peerVoiceHealWait = const Duration(seconds: 4);

  void _watchPeerVoice(RTCPeerConnection pc) {
    _peerVoiceWatch?.cancel();
    _peerVoiceWatch = Timer(peerVoiceHealWait, () {
      _peerVoiceWatch = null;
      if (!identical(_pc, pc)) return;
      _log('[HOLLOW-VOICE] The peer voice rode a section we stopped and it '
          'never offered again; asking for a media rebuild');
      onMediaRebuildWanted?.call();
    });
  }

  /// Checks, behind the swap lock, that our live mic still rides a live
  /// section of [pc] after a remote description; else sends it again.
  /// How long one swap or heal may hold [_micSwapLock] (see the voice
  /// channel twin).
  @visibleForTesting
  static Duration micSwapBound = const Duration(seconds: 20);

  /// A native re-offer step that does not answer within this has failed.
  @visibleForTesting
  static Duration nativeStepBound = const Duration(seconds: 10);

  Future<void> _releasedAfter(Future<Object?> run, String what) => run
          .then<void>((_) {})
          .timeout(micSwapBound, onTimeout: () {
        _log('[HOLLOW-VOICE] A mic $what still runs after '
            '${micSwapBound.inSeconds}s; the next one goes ahead');
      }).catchError((_) {});

  void _scheduleMicHeal(RTCPeerConnection pc) {
    // Whoever queues behind this must not wait for a failure of it.
    unawaited(_withMic('heal', () => _healLostSection(pc, 'audio'))
        .catchError((Object e) => _log('[HOLLOW-VOICE] Mic heal: $e')));
    if (!_isVideoEnabled) return;
    // Behind the camera's own lock: a change under way adds a sender too.
    unawaited(_withCamera(() => _healLostSection(pc, 'video'))
        .catchError((Object e) => _log('[HOLLOW-VOICE] Camera heal: $e')));
  }

  /// The peer stopped the section our mic or camera rides: that track goes on
  /// a fresh sender and the call owner offers again; past its budget the
  /// media session is rebuilt instead.
  Future<void> _healLostSection(RTCPeerConnection pc, String kind) async {
    if (await _healLostTrack(pc, kind)) onMicResent?.call();
  }

  Future<bool> _healLostTrack(RTCPeerConnection pc, String kind) async {
    final audio = kind == 'audio';
    if (!audio && !_isVideoEnabled) return false;
    // On no section because it could not be sealed: not a lost one.
    if (audio && _micTries.off) return false;
    final stream = audio ? _localStream : _localVideoStream;
    final tracks = (audio ? stream?.getAudioTracks() : stream?.getVideoTracks()) ??
        const <MediaStreamTrack>[];
    if (stream == null || tracks.isEmpty || !identical(_pc, pc)) return false;
    final loss = await sectionLost(pc, tracks.first);
    bool same() =>
        identical(_pc, pc) &&
        identical(audio ? _localStream : _localVideoStream, stream);
    if (loss == null || !same()) return false;
    if (_micHeals.admit('call/$kind') != Duration.zero) {
      onMediaRebuildWanted?.call();
      return false;
    }
    final what = audio ? 'mic' : 'camera';
    _log('[HOLLOW-VOICE] Our $what rode a section the peer stopped, sending it again');
    try {
      if (loss.stale != null) await pc.removeTrack(loss.stale!);
    } catch (_) {}
    try {
      if (audio) {
        if (!await _sendMic(pc, tracks.first, stream)) return false;
      } else if (!await _sendCamera(pc, stream)) {
        await _loseCamera();
        return false;
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] Re-adding the $what failed: $e');
      onMediaRebuildWanted?.call();
      return false;
    }
    return true;
  }

  /// Fired (throttled) when a cryptor reports a sustained failure state: the
  /// provider re-applies the call key. The DM key is static, so a failure is
  /// almost always a wedged binding or a lost key apply.
  void Function()? onSframeHealNeeded;
  DateTime? _lastSframeHealPing;

  /// The init of [_frameCryptor], begun once per connection.
  Future<void>? _cryptorReady;

  /// The connection's cryptor service, made with its first sender. Throws when
  /// native refuses it or the call moved on meanwhile.
  Future<FrameCryptorService> _cryptor() async {
    final fc = _frameCryptor ??= FrameCryptorService(factory: debugCryptorFactory);
    try {
      await (_cryptorReady ??= _initCryptor(fc));
    } catch (_) {
      // The next try begins afresh.
      if (identical(_frameCryptor, fc)) _cryptorReady = null;
      rethrow;
    }
    if (!identical(_frameCryptor, fc)) {
      await fc.dispose();
      throw const MediaSuperseded();
    }
    return fc;
  }

  Future<void> _initCryptor(FrameCryptorService fc) async {
    await fc.init(sharedKey: true);
    fc.onCryptorStateChanged = (participantId, kind, isReceiver, st) {
      if (!FrameCryptorService.isFailureState(st)) return;
      final now = DateTime.now();
      if (_lastSframeHealPing != null &&
          now.difference(_lastSframeHealPing!) < const Duration(seconds: 5)) {
        return;
      }
      _lastSframeHealPing = now;
      _log('[HOLLOW-VOICE] SFrame cryptor failing ($kind '
          '${isReceiver ? 'rx' : 'tx'}: $st) — healing');
      unawaited(rebindSframeReceivers());
      onSframeHealNeeded?.call();
    };
  }

  /// Public rebind for the heal path: re-binds the receiver cryptor to the
  /// newest inbound audio receiver.
  Future<void> rebindSframeReceivers() async {
    await _rebindSframeAudioReceiver(null);
    await _bindSframeVideoReceiver(null, fresh: true);
  }

  /// Sets the SFrame encryption key for this DM call, called by CallNotifier
  /// after key exchange via signaling.
  Future<void> setSframeKey(String peerId, Uint8List key) async {
    if (_pc == null) return;

    final fc = await _cryptor();
    if (_pc == null) return;
    _audioGuard(_pc!).attach();
    // rotateKey, not setSharedKey: it also updates the key index on existing
    // cryptors, so a re-keyed call never leaves one pointed at a stale index.
    await fc.rotateKey(0, key);

    try {
      final voice = await _audioGuard(_pc!)
          .voiceToOpen(_frameCryptor!.boundReceiver(peerId));
      if (voice != null) {
        await _frameCryptor!.enableForReceiver(peerId, voice);
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] Failed to enable SFrame receiver: $e');
    }
    if (!await _sealCamera()) unawaited(_withCamera(_loseCamera));
    await _bindSframeVideoReceiver(null);
    // [_sendMic] sealed it before the key; a sender that came another way is
    // sealed here, behind the lock, or a switch under way loses its cryptor.
    if (!fc.sealedKinds(peerId).contains('audio')) {
      await _withMic('seal', () async {
        final pc = _pc;
        final sender = pc == null ? null : await _micSender(pc);
        if (sender != null) await _sealMic(pc!, sender);
      });
    }

    _log('[HOLLOW-VOICE] SFrame E2EE enabled for DM call with $peerId');
  }

  /// The remote ICE username fragment from the last remote description.
  ///
  /// A change in it IS an ICE restart, and the same signal on BOTH sides: per
  /// spec the answerer must generate fresh credentials to answer a restart
  /// offer, so one check wherever a remote description is set catches both.
  String? _remoteIceUfrag;

  /// When the last SFrame re-assert ran, to collapse the two triggers that
  /// legitimately arrive together on one recovery.
  DateTime? _lastSframeHeal;

  /// Record the remote ICE credentials from [sdp]. Returns true when they
  /// CHANGED, meaning the transport underneath us was rebuilt.
  bool _noteRemoteIceCredentials(String sdp) {
    final ufrag = iceUfragOf(sdp);
    if (ufrag == null) return false;
    final changed = _remoteIceUfrag != null && _remoteIceUfrag != ufrag;
    _remoteIceUfrag = ufrag;
    return changed;
  }

  /// Makes the decryptors again after the ICE transport was rebuilt underneath
  /// us: no new transceiver appears then, so `onTrack` never fires and the
  /// ordinary rebind path is never reached.
  ///
  /// Our own senders are left alone. libwebrtc keeps a frame transformer on the
  /// RtpSender, and an ICE restart changes neither the sender nor its SSRC, so
  /// the cryptors go on sealing (m150 `RtpSenderBase::SetSsrcTask`). Making one
  /// again would send frames as they are until the new one is switched on, and
  /// silencing the microphone for that long closes the device.
  Future<void> healSframeAfterTransportRebuild() async {
    final peerId = _activePeerId;
    final fc = _frameCryptor;
    if (peerId == null || fc == null || !fc.isEnabled) return;

    // Two independent triggers reach this (a changed remote ufrag, and a
    // lapse that recovered after restarts) and on a healthy recovery they
    // fire milliseconds apart. Short window on purpose: a genuine SECOND
    // rebuild seconds later still gets its own heal.
    final now = DateTime.now();
    final last = _lastSframeHeal;
    if (last != null && now.difference(last) < const Duration(seconds: 2)) {
      _log('[HOLLOW-VOICE] SFrame re-assert skipped (just did one)');
      return;
    }
    _lastSframeHeal = now;

    _log('[HOLLOW-VOICE] Transport rebuilt — making the decryptors again');
    try {
      final pc = _pc;
      final inbound = pc == null
          ? null
          : await _audioGuard(pc).voiceToOpen(fc.boundReceiver(peerId));
      // WHICH object we bound to, not just that we bound: a re-assert that
      // reports success and still decrypts to noise is almost always bound
      // to a stale transceiver, and without the id that is unanswerable
      // from a log.
      _log('[HOLLOW-VOICE] SFrame re-assert target: '
          'recv=${inbound?.receiverId} recvMuted=${inbound?.track?.muted}');
      if (inbound == null) {
        await fc.disableReceiver(peerId);
      } else {
        await fc.rebindReceiver(peerId, inbound, kind: 'audio', fresh: true);
      }
      await _bindSframeVideoReceiver(null, fresh: true);
      _log('[HOLLOW-VOICE] SFrame re-asserted after transport rebuild');
    } catch (e) {
      _log('[HOLLOW-VOICE] SFrame re-assert failed: $e');
    }
  }

  /// Puts the camera's SFrame cryptor on its CURRENT sender (each enable or
  /// device switch adds a new one), or drops it when the camera is off.
  /// [fresh]: the caller just added it, whose id can repeat the replaced
  /// sender's (libwebrtc names a sender after its track). False when a camera
  /// is left without a cryptor ([_sealCamera] acts on it).
  Future<bool> _bindSframeVideoSender({bool fresh = false}) async {
    final peerId = _activePeerId;
    final fc = _frameCryptor;
    final pc = _pc;
    if (peerId == null || fc == null || pc == null) return false;
    try {
      RTCRtpSender? live;
      for (final s in await pc.getSenders()) {
        if (s.track?.kind == 'video') live = s;
      }
      if (live == null) {
        await fc.disableSender(peerId, kind: 'video');
        return true;
      }
      final bind =
          await fc.rebindSender(peerId, live, kind: 'video', fresh: fresh);
      _log('[HOLLOW-VOICE] SFrame on the camera sender ${live.senderId}: '
          '${bind.name}');
      return bind != SframeBind.failed && bind != SframeBind.unkeyed;
    } catch (e) {
      _log('[HOLLOW-VOICE] SFrame camera sender bind failed: $e');
      return false;
    }
  }

  /// The camera receiver a decryptor belongs on: the one the peer sends on,
  /// else, with a negotiation still under way, the newest.
  Future<RTCRtpReceiver?> _cameraToOpen(RTCPeerConnection pc) async =>
      await videoReceiverInUse(pc) ??
      (await pc.getReceivers())
          .where((r) => r.track?.kind == 'video')
          .lastOrNull;

  /// Puts the camera decryptor on [receiver], else on the video receiver the
  /// peer sends on; [fresh] re-creates it on a binding that may be wedged.
  Future<void> _bindSframeVideoReceiver(RTCRtpReceiver? receiver,
      {bool fresh = false}) async {
    final peerId = _activePeerId;
    final fc = _frameCryptor;
    final pc = _pc;
    if (peerId == null || fc == null || pc == null || !fc.isEnabled) return;
    try {
      final target = receiver ?? await _cameraToOpen(pc);
      if (target == null) return;
      if (fresh) await fc.disableReceiver(peerId, kind: 'video');
      await fc.rebindReceiver(peerId, target, kind: 'video');
      _log('[HOLLOW-VOICE] SFrame on the camera receiver ${target.receiverId}');
    } catch (e) {
      _log('[HOLLOW-VOICE] SFrame camera receiver bind failed: $e');
    }
  }

  Future<void> _rebindSframeAudioReceiver(RTCRtpReceiver? receiver) async {
    final peerId = _activePeerId;
    if (peerId == null) return;
    final fc = _frameCryptor;
    if (fc == null || !fc.isEnabled) return;
    try {
      final pc = _pc;
      if (pc == null) return;
      final target = receiver ??
          await _audioGuard(pc).voiceToOpen(fc.boundReceiver(peerId));
      if (target == null) return;
      final bind = await fc.rebindReceiver(peerId, target,
          kind: 'audio', fresh: true);
      _log('[HOLLOW-VOICE] SFrame receiver re-bound to ${target.receiverId} '
          '(${bind.name})');
    } catch (e) {
      _log('[HOLLOW-VOICE] SFrame receiver rebind failed: $e');
    }
  }

  Future<void> dispose() async => endCall();

  // Private: peer connection

  Future<void> _initPeerConnection(
      int build, String peerId, String callId) async {
    _tearingDown = false;
    _remoteIceUfrag = null;
    _lastSframeHeal = null;
    if (_pc != null) {
      _audioGuards[_pc!]?.close();
      await _pc!.close();
      await _pc!.dispose();
      _pc = null;
    }
    _discardPendingCandidates('initPeerConnection', keepCallId: callId);
    _remoteDescriptionSet = false;

    final config = iceConfigFor?.call(peerId) ?? iceServers;
    _relayOnly = isRelayOnlyConfig(config);
    _logIceServerConfig(config);

    final pc = await pcFactory(config);
    if (build != _build) {
      await _closePeerConnection(pc);
      throw const MediaSuperseded();
    }
    _pc = pc;

    pc.onIceCandidate = (candidate) => _audioGuard(pc)
        .candidate(() => _sendLocalIceCandidate(peerId, callId, candidate));

    _watchTracks(pc, peerId);

    pc.onIceConnectionState = (iceState) {
      _log('[HOLLOW-VOICE] ICE connection state: $iceState');
      if (iceState == RTCIceConnectionState.RTCIceConnectionStateConnected ||
          iceState == RTCIceConnectionState.RTCIceConnectionStateCompleted) {
        CallSetupTrace.markCurrent(CallSetupTrace.kIceConnected);
      }
    };

    pc.onIceGatheringState = (gatherState) {
      _log('[HOLLOW-VOICE] ICE gathering state: $gatherState');
      if (gatherState ==
          RTCIceGatheringState.RTCIceGatheringStateComplete) {
        CallSetupTrace.markCurrent(CallSetupTrace.kGatherDone);
      }
    };

    pc.onConnectionState =
        (state) => _onConnectionStateChanged(pc, peerId, state);
  }

  void _logIceServerConfig(Map<String, dynamic> config) {
    final servers = (config['iceServers'] as List?) ?? [];
    final hasTurn = servers.any((s) {
      final urls = s['urls'];
      if (urls is String) return urls.startsWith('turn');
      if (urls is List) return urls.any((u) => u.toString().startsWith('turn'));
      return false;
    });
    _log('[HOLLOW-VOICE] Creating PC with ${servers.length} ICE server groups, '
        'TURN=$hasTurn relayOnly=$_relayOnly');
  }

  /// Forwards a freshly gathered local candidate to the peer via call
  /// signaling.
  void _sendLocalIceCandidate(
      String peerId, String callId, RTCIceCandidate candidate) {
    if (candidate.candidate == null || candidate.candidate!.isEmpty) return;
    final c = candidateForLeg(candidate.candidate!, relayOnly: _relayOnly);
    if (c == null) return;
    final type = c.contains('typ host')
        ? 'host'
        : c.contains('typ srflx')
            ? 'srflx'
            : c.contains('typ relay')
                ? 'relay'
                : 'unknown';
    _log('[HOLLOW-VOICE] ICE candidate: $type mid=${candidate.sdpMid}');
    // First of each type only: when the srflx arrives is what decides
    // whether a direct pair could have raced.
    if (type != 'unknown') CallSetupTrace.markCurrent('cand-$type');
    final payload = jsonEncode({
      'call_id': callId,
      'candidate': c,
      'sdpMid': candidate.sdpMid,
      'sdpMLineIndex': candidate.sdpMLineIndex,
    });
      // .catchError, not try/catch: a sync try/catch around the un-awaited
      // Future catches nothing. Safe to swallow, since candidates are
      // best-effort and the connection renegotiates without this one.
    network_api.callSendSignal(
      peerId: peerId,
      signalType: 'ice',
      payload: payload,
    ).catchError((_) {});
  }

  /// Body of pc.onTrack — audio auto-plays, video needs a renderer.
  void _onRemoteTrack(
      RTCPeerConnection pc, String peerId, RTCTrackEvent event) {
    _log('[HOLLOW-VOICE] Remote track: ${event.track.kind} '
        'id=${event.track.id} streams=${event.streams.length}');

    if (event.track.kind == 'video') {
      // Every camera enable on the far side is a new transceiver.
      unawaited(_bindSframeVideoReceiver(event.receiver));
      _handleRemoteVideoTrack(peerId, event);
    } else if (event.track.kind == 'audio') {
      // A remote mid-call mic switch lands as a NEW transceiver while the
      // SFrame decryptor is still bound to the dead receiver, so without a
      // rebind the fresh track plays as ciphertext. No-op before the key
      // exchange.
      unawaited(_rebindSframeAudioReceiver(event.receiver));
      final receiver = event.receiver;
      // During an entire-screen share a new voice would otherwise play from
      // hollow.exe straight into the shared audio.
      if (receiver != null && _redirect.admit(receiver)) {
        unawaited(Helper.voiceRedirectStart([
          (receiver: receiver, volume: _audioGuard(pc).volumeNow(receiver)),
        ]));
      }
    }
  }

  /// Body of pc.onConnectionState. Reports what happened and decides nothing:
  /// every state, `disconnected` included, is forwarded to [onTransportState]
  /// untouched.
  void _onConnectionStateChanged(RTCPeerConnection pc, String peerId,
      RTCPeerConnectionState state) {
    _log('[HOLLOW-VOICE] Connection state: $state');
    // One a rebuild replaced reports its own `closed`, which is not the call's.
    if (!identical(_pc, pc)) return;
    if (state == RTCPeerConnectionState.RTCPeerConnectionStateConnected) {
      // Mark BEFORE the callback: the provider finishes the trace there.
      CallSetupTrace.markCurrent(CallSetupTrace.kConnected);
      onConnected?.call(peerId);
      unawaited(_restoreVolume(pc));
      _logIceRoute(pc, peerId);
    }
    if (_tearingDown) return;
    onTransportState?.call(state);
  }

  /// A voice that did not take its volume with its description takes it now,
  /// or a moment later.
  Future<void> _restoreVolume(RTCPeerConnection pc) async {
    if (await _audioGuard(pc).refreshVolumes()) return;
    await Future<void>.delayed(const Duration(milliseconds: 800));
    if (identical(_pc, pc)) await _audioGuard(pc).refreshVolumes();
  }

  /// Restarts ICE on the live call, so the next renegotiation offer carries
  /// fresh credentials and re-runs the connectivity checks.
  ///
  /// Make-before-break by construction: media keeps flowing on the existing
  /// pair until the new one connects. The caller must follow with a
  /// renegotiation offer; `ice_repair.dart` says why it is `restartIce()`.
  Future<bool> restartIce() async {
    final pc = _pc;
    if (pc == null) return false;
    return restartIceOn(pc);
  }

  /// Post-connect diagnostic: which ICE route the succeeded pair took.
  Future<void> _logIceRoute(RTCPeerConnection pc, String peerId) async {
    final route = await probeIceRoute(() => pc);
    _log(route == null
        ? '[HOLLOW-VOICE] ICE route to $peerId: no succeeded candidate pair found'
        : '[HOLLOW-VOICE] ICE route to $peerId: $route');
  }

  // Private: audio

  /// Captures microphone audio into [_localStream], BEFORE the peer
  /// connection exists so getUserMedia latency (100-500 ms on Windows) does
  /// not eat into the ICE gathering window.
  Future<void> _captureLocalAudio(int build) async {
    // Send the chain's settings (the first send creates the chain in the
    // background, while getUserMedia runs) and decide the WebRTC-NS fallback
    // BEFORE building constraints: a device whose chain already failed keeps
    // WebRTC NS from the very first frame.
    await _syncVoiceChain();
    final audioConstraints = <String, dynamic>{
      'echoCancellation': true,
      // WebRTC NS off while the chain suppresses (unless fallback re-armed).
      'noiseSuppression': _wantWebrtcNs,
      'googNoiseSuppression': _wantWebrtcNs,
      // AGC OFF: WebRTC's AGC targets about -18 dBFS and on desktop rides
      // the OS mic slider DOWN to hold it, fighting the voice chain's
      // leveler, which is why the mic read "quiet no matter what" and
      // boosting distorted. The chain owns loudness instead, keeping AEC.
      // iOS already forces APM-AGC off and uses Apple VPIO, which must NOT
      // be bypassed. See project_voice_agc_loudness_rvox.
      'autoGainControl': false,
      'googAutoGainControl': false,
    };
    // Windows selects the input by 'sourceId'; 'deviceId' would select an
    // output device in GetUserAudio.
    if (preferredAudioInputDeviceId != null) {
      audioConstraints['optional'] = [
        {'sourceId': preferredAudioInputDeviceId}
      ];
      _log('[HOLLOW-VOICE] Requesting input device: $preferredAudioInputDeviceId');
    }

    final constraints = {
      'audio': audioConstraints,
      'video': false,
    };

    // Listening for the overlay gives the mic back before the call opens it.
    await overlayMic.yieldToCall(OverlayMicHold.dmCall);
    // A call that ended meanwhile already ran its release; nobody else will.
    if (!(isCallLive?.call() ?? true)) {
      overlayMic.release(OverlayMicHold.dmCall);
    }
    // Never open the microphone for a call that is already gone.
    _checkBuild(build);

    try {
      _localStream = await _capture(build, constraints);
      _capturedAudioInputDeviceId = preferredAudioInputDeviceId;
      final audioTracks = _localStream!.getAudioTracks();
      _log('[HOLLOW-VOICE] Got local audio, '
          'tracks: ${audioTracks.length}'
          '${audioTracks.isNotEmpty ? ", label=${audioTracks.first.label}" : ""}');

      // The input threshold rides the same process-global processor; NOT
      // setVolume(), which only scales remote tracks.
      try {
        await InputGate.reapply();
      } catch (e) {
        _log('[HOLLOW-VOICE] Failed to apply the input threshold: $e');
      }

      // Do NOT bypass Apple's Voice-Processing IO to recover its playback
      // attenuation: the bypass kills Apple's hardware AEC, giving echo on
      // every route and a feedback howl on the loudspeaker that persists
      // after toggling back. The sender-side chain already delivers hot
      // audio, so VPIO's attenuation is affordable.

      if (preferredAudioOutputDeviceId != null) {
        try {
          await Helper.selectAudioOutput(preferredAudioOutputDeviceId!);
          _log('[HOLLOW-VOICE] Audio output set to $preferredAudioOutputDeviceId');
        } catch (e) {
          _log('[HOLLOW-VOICE] Failed to set audio output: $e');
        }
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] Failed to get microphone: $e');
      rethrow;
    }
  }

  /// Applies new voice chain settings live. True when the mic was
  /// re-captured (WebRTC's own NS is a capture constraint, and it flips when
  /// the chain's noise suppression does), and the caller MUST then send a
  /// renegotiation offer, same contract as [setAudioInputDevice].
  Future<bool> updateVoiceChain(VoiceChainSettings settings) async {
    final wasWebrtcNs = _wantWebrtcNs;
    voiceChain = settings;
    // Judged now, not after the native hop: a change that lands meanwhile
    // flips it back, and each flip owns its re-capture.
    final flipped = _wantWebrtcNs != wasWebrtcNs;
    try {
      if (!await VoiceChainNative.apply(settings)) {
        _log('[HOLLOW-VOICE] Voice chain refused the settings');
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] Voice chain update failed: $e');
    }
    _log('[HOLLOW-VOICE] Updated voice chain: preset=${settings.preset.wire} '
        'ns=${settings.ns.on}');
    if (!flipped) return false;
    if (_pc == null || _localStream == null) return false;
    return _recaptureMic(_capturedAudioInputDeviceId);
  }

  /// Turns the chain's noise suppression on or off, keeping the rest; see
  /// [updateVoiceChain].
  Future<bool> updateNoiseSuppression(bool on) => updateVoiceChain(
      voiceChain.edit((s) => s.copyWith(ns: s.ns.copyWith(on: on))));

  /// Post-start safety net: if the chain reports its noise suppression cannot
  /// run here while WebRTC NS is off, re-arm WebRTC NS and re-capture, since
  /// a call must never sit with NO suppression. True when the caller must
  /// renegotiate. Always logs the chain's state (frames > 0 is the proof it
  /// ran).
  Future<bool> reconcileVoiceChain() async {
    Map<String, dynamic> level;
    try {
      level = await Helper.getCaptureLevel();
    } catch (_) {
      return false;
    }
    _noteVoiceChain(level);
    if (!voiceChain.ns.on || _nsFallbackOn) return false;
    if (!VoiceChainNative.noiseSuppressionDown(level)) return false;
    _nsFallbackOn = true;
    _log('[HOLLOW-VOICE] Voice chain noise suppression cannot run here; '
        'falling back to WebRTC NS');
    if (_pc == null || _localStream == null) return false;
    return _recaptureMic(_capturedAudioInputDeviceId);
  }

  /// Records the chain's state and logs the reading when it moved (the first
  /// one always: frames > 0 there is the proof the chain ran).
  void _noteVoiceChain(Map<String, dynamic> level) {
    lastVoiceChainState = VoiceChainNative.voiceOf(level)?['state'] as String?;
    final key = VoiceChainNative.stateKey(level);
    if (key == _lastVoiceChainKey) return;
    _lastVoiceChainKey = key;
    _log('[HOLLOW-VOICE] Voice chain: ${VoiceChainNative.describe(level)}');
  }

  /// Pushes the chain's settings into the native chain and decides the
  /// fallback before the mic opens: it waits (bounded) for a chain still
  /// being created, and a chain that failed, or is still loading past the
  /// bound, gets WebRTC NS from the first frame.
  Future<void> _syncVoiceChain() async {
    try {
      await VoiceChainNative.apply(voiceChain);
      final waited = Stopwatch()..start();
      final level = await VoiceChainNative.settledLevel();
      // Still loading past the bound: WebRTC NS covers this capture (never
      // raw input); the fallback then holds for the service's life.
      _nsFallbackOn = voiceChain.ns.on &&
          (VoiceChainNative.noiseSuppressionDown(level) ||
              VoiceChainNative.stillLoading(level));
      _log('[HOLLOW-VOICE] Voice chain at capture: '
          '${VoiceChainNative.describe(level)} (webrtcNsFallback=$_nsFallbackOn, '
          'waited ${waited.elapsedMilliseconds} ms)');
    } catch (e) {
      _log('[HOLLOW-VOICE] Voice chain sync failed: $e');
    }
  }

  /// Adds pre-captured audio tracks, immediately after _initPeerConnection.
  /// Awaited: Windows publishes on a worker, so the offer must wait for it.
  Future<void> _addLocalAudioTracks(int build) async {
    final pc = _pc;
    final stream = _localStream;
    final track = stream?.getAudioTracks().firstOrNull;
    if (pc == null || track == null) return;
    await _sendMic(pc, track, stream!, superseded: () => build != _build);
  }

  // Private: video

  Future<void> _handleRemoteVideoTrack(
      String peerId, RTCTrackEvent event) async {
      // Stash the OLD renderer and stream to dispose AFTER the new renderer
      // is built, so a dispose failure on the old cannot trash the new one
      // we still need.
    final oldRenderer = _remoteRenderer;
    final oldStream = _remoteStream;
    final oldWasSynthetic = _remoteStreamIsSynthetic;
    final build = _build;

    try {
      // Prefer the event-provided stream (libwebrtc owns it, we must NOT
      // dispose it); fall back to a synthetic one when the event came with
      // streams=0, a Windows renegotiation quirk.
      MediaStream newStream;
      bool newIsSynthetic;
      if (event.streams.isNotEmpty) {
        newStream = event.streams.first;
        newIsSynthetic = false;
        _log('[HOLLOW-VOICE] Using stream from onTrack event '
            '(streams=${event.streams.length})');
      } else {
        _log('[HOLLOW-VOICE] onTrack fired with streams=0, creating '
            'synthetic stream');
        newStream =
            await createLocalMediaStream('remote-video-${event.track.id}');
        await newStream.addTrack(event.track);
        newIsSynthetic = true;
      }

      final newRenderer = RTCVideoRenderer();
      await newRenderer.initialize();
      if (build != _build) {
        await _disposeStaleRemoteMedia(newRenderer, newStream, newIsSynthetic);
        return;
      }
      newRenderer.srcObject = newStream;
      _log('[HOLLOW-VOICE] Remote video renderer initialized, '
          'track=${event.track.id}, stream=${newStream.id}');

      // Commit the new state BEFORE disposing the old, so even a throw
      // leaves us with a working renderer.
      _remoteRenderer = newRenderer;
      _remoteStream = newStream;
      _remoteStreamIsSynthetic = newIsSynthetic;

      await _disposeReplacedRemoteMedia(
          oldRenderer, oldStream, oldWasSynthetic);

      // Let the renderer settle before RTCVideoView sees it, then notify.
      await Future.delayed(const Duration(milliseconds: 100));
      onRemoteVideoTrack?.call(peerId);
      _scheduleVideoStatsProbes('recv');

      _scheduleRendererReassert(newRenderer, newStream);
    } catch (e) {
      _log('[HOLLOW-VOICE] ERROR handling remote video track: $e');
      // Do not trash existing state on error; the previous renderer may
      // still be usable.
    }
  }

  /// Best-effort dispose of the previous remote renderer and stream AFTER
  /// the new one is committed. Only synthetic streams are disposed: streams
  /// from onTrack belong to libwebrtc and disposing them throws "not found".
  Future<void> _disposeReplacedRemoteMedia(RTCVideoRenderer? oldRenderer,
      MediaStream? oldStream, bool oldWasSynthetic) async {
    if (oldRenderer != null) {
      try {
        oldRenderer.srcObject = null;
        await oldRenderer.dispose();
      } catch (e) {
        _log('[HOLLOW-VOICE] Old renderer dispose failed (non-fatal): $e');
      }
    }
    if (oldStream != null && oldWasSynthetic) {
      try {
        await oldStream.dispose();
      } catch (e) {
        _log('[HOLLOW-VOICE] Old synthetic stream dispose failed '
            '(non-fatal): $e');
      }
    }
  }

  /// Re-asserts the native track binding: on iOS the first srcObject bind can
  /// race the native stream's track-list population, leaving the renderer
  /// silently trackless and black until a NEW renderer binds on the next
  /// toggle. Re-setting srcObject re-runs the native lookup and is idempotent
  /// when the first bind worked. renderer.value says whether frames ever
  /// reached the texture.
  void _scheduleRendererReassert(
      RTCVideoRenderer newRenderer, MediaStream newStream) {
    for (final d in const [
      Duration(milliseconds: 400),
      Duration(milliseconds: 1200),
    ]) {
      Future.delayed(d, () {
        if (_remoteRenderer != newRenderer || _remoteStream != newStream) {
          return; // superseded by a newer track
        }
        _log('[HOLLOW-VOICE] Remote renderer value before re-assert: '
            '${newRenderer.value}');
        try {
          newRenderer.srcObject = newStream;
        } catch (e) {
          _log('[HOLLOW-VOICE] Renderer binding re-assert failed: $e');
        }
      });
    }
  }

  Future<void> _initLocalRenderer(int build) async {
    final old = _localRenderer;
    _localRenderer = null;
    if (old != null) {
      old.srcObject = null;
      await old.dispose();
    }
    final renderer = RTCVideoRenderer();
    await renderer.initialize();
    if (build != _build) {
      await renderer.dispose();
      throw const MediaSuperseded();
    }
    _localRenderer = renderer;
    renderer.srcObject = _localVideoStream;
    _log('[HOLLOW-VOICE] Local video renderer initialized');
  }

  // Private: helpers

  /// Drops queued candidates that do NOT belong to [keepCallId], saying so
  /// when there were any; a null [keepCallId] drops everything.
  ///
  /// Keyed rather than a blanket clear because dropping a candidate for the
  /// call being set up is a real loss: the peer sends each one exactly once,
  /// so a discarded one is gone for the lifetime of the call and the
  /// connection has to survive on whatever travels the other way.
  void _discardPendingCandidates(String where, {String? keepCallId}) {
    final dropped = _pendingCandidates.discardExcept(keepCallId);
    if (dropped == 0) return;
    _log('[HOLLOW-VOICE] Discarding $dropped queued ICE candidate(s) at $where');
    CallSetupTrace.markCurrent(CallSetupTrace.kCandDropped);
  }

  /// Hands the active call's queued candidates to the peer connection. Only
  /// that call's: an entry for any other is stale by definition and libwebrtc
  /// would reject it against these ICE credentials.
  Future<void> _flushPendingCandidates() async {
    final pc = _pc;
    final callId = _activeCallId;
    if (pc == null || callId == null) return;
    final ready = _pendingCandidates.take(callId);
    if (ready.isEmpty) return;
    _log('[HOLLOW-VOICE] Flushing ${ready.length} pending ICE candidates');
    for (var i = 0; i < ready.length; i++) {
      // The flush outlives an await per candidate; a teardown or rebuild in
      // between owns the call now, and these belong to the old ICE session.
      if (!identical(_pc, pc) || _activeCallId != callId) {
        _log('[HOLLOW-VOICE] Peer connection gone mid-flush, dropping '
            '${ready.length - i} queued ICE candidate(s)');
        return;
      }
      try {
        await pc.addCandidate(ready[i]);
      } catch (e) {
        _log('[HOLLOW-VOICE] Failed to add queued ICE candidate: $e');
      }
    }
  }

  /// Munges the Opus fmtp line in the SDP to set bitrate and stereo, which is
  /// what controls the audio quality actually sent over the wire.
  String _mungeOpusParams(String sdp) {
    final opusPt = _findOpusPayloadType(sdp);
    if (opusPt == null) return sdp; // No Opus found, return as-is.

    final params = <String>[
      'minptime=10',
      'useinbandfec=1',
      'maxaveragebitrate=$opusBitrate',
      if (opusStereo) 'stereo=1',
      if (opusStereo) 'sprop-stereo=1',
    ];

    _log('[HOLLOW-VOICE] Opus SDP munge: PT=$opusPt '
        'bitrate=$opusBitrate stereo=$opusStereo');

    final fmtpPrefix = 'a=fmtp:$opusPt ';
    final lines = sdp.split('\r\n');
    final result = <String>[];
    bool replaced = false;
    for (final line in lines) {
      if (line.startsWith(fmtpPrefix)) {
        result.add('$fmtpPrefix${params.join(';')}');
        replaced = true;
      } else {
        result.add(line);
      }
    }
    if (!replaced) {
      return _insertFmtpAfterRtpmap(
          result, opusPt, '$fmtpPrefix${params.join(';')}');
    }
    return result.join('\r\n');
  }

  String? _findOpusPayloadType(String sdp) {
    for (final line in sdp.split('\r\n')) {
      final match = RegExp(r'a=rtpmap:(\d+)\s+opus/48000', caseSensitive: false)
          .firstMatch(line);
      if (match != null) {
        return match.group(1);
      }
    }
    return null;
  }

  /// Inserts [fmtpLine] directly after the Opus a=rtpmap line and rejoins the
  /// SDP, for an offer or answer that had no fmtp line to replace.
  String _insertFmtpAfterRtpmap(
      List<String> lines, String opusPt, String fmtpLine) {
    final rtpmapLine = 'a=rtpmap:$opusPt ';
    final insertResult = <String>[];
    for (final line in lines) {
      insertResult.add(line);
      if (line.startsWith(rtpmapLine)) {
        insertResult.add(fmtpLine);
      }
    }
    return insertResult.join('\r\n');
  }

  /// Dumps video RTP stats, diagnostics for the remote-camera black screen.
  /// The sender's outbound probe shows whether frames are encoded at all, the
  /// receiver's inbound probe whether they arrive and decode.
  Future<void> _probeVideoStats(String label) async {
    final pc = _pc;
    if (pc == null) return;
    try {
      final reports = await pc.getStats();
      for (final r in reports) {
        if (r.type == 'codec') {
          _logVideoCodecStat(label, r);
        } else if (r.type == 'inbound-rtp' || r.type == 'outbound-rtp') {
          _logVideoRtpStat(label, r);
        }
      }
    } catch (e) {
      _log('[HOLLOW-VIDEO-STATS] $label probe failed: $e');
    }
  }

  void _logVideoCodecStat(String label, StatsReport r) {
    final v = r.values;
    final mime = (v['mimeType'] ?? '').toString().toLowerCase();
    if (!mime.startsWith('video')) return;
    _log('[HOLLOW-VIDEO-STATS] $label codec id=${r.id}: '
        '${v['mimeType']} payloadType=${v['payloadType']} '
        'fmtp=${v['sdpFmtpLine']}');
  }

  void _logVideoRtpStat(String label, StatsReport r) {
    final v = r.values;
    final kind = (v['kind'] ?? v['mediaType'] ?? '').toString();
    if (kind != 'video') return;
    if (r.type == 'inbound-rtp') {
      _log('[HOLLOW-VIDEO-STATS] $label inbound: '
          'bytes=${v['bytesReceived']} packets=${v['packetsReceived']} '
          'framesReceived=${v['framesReceived']} '
          'framesDecoded=${v['framesDecoded']} '
          'framesDropped=${v['framesDropped']} '
          'keyFramesDecoded=${v['keyFramesDecoded']} '
          'pli=${v['pliCount']} nack=${v['nackCount']} '
          'size=${v['frameWidth']}x${v['frameHeight']} '
          'decoder=${v['decoderImplementation']} '
          'codecId=${v['codecId']}');
    } else {
      _log('[HOLLOW-VIDEO-STATS] $label outbound: '
          'bytes=${v['bytesSent']} packets=${v['packetsSent']} '
          'framesEncoded=${v['framesEncoded']} '
          'framesSent=${v['framesSent']} '
          'keyFramesEncoded=${v['keyFramesEncoded']} '
          'size=${v['frameWidth']}x${v['frameHeight']} '
          'encoder=${v['encoderImplementation']} '
          'qualityLimitation=${v['qualityLimitationReason']} '
          'codecId=${v['codecId']}');
    }
  }

  /// Probes a few times after a video track appears, since one snapshot
  /// cannot distinguish "never started" from "stalled".
  void _scheduleVideoStatsProbes(String label) {
    for (final delay in const [
      Duration(seconds: 2),
      Duration(seconds: 6),
      Duration(seconds: 12),
    ]) {
      Future.delayed(delay, () => _probeVideoStats(label));
    }
  }

  void _dumpSdp(String label, String sdp) {
    _log('[HOLLOW-SDP-DUMP] === $label (${sdp.length} bytes) ===');
    for (final line in sdp.split('\r\n')) {
      if (line.startsWith('m=') ||
          line.startsWith('a=sendrecv') ||
          line.startsWith('a=recvonly') ||
          line.startsWith('a=sendonly') ||
          line.startsWith('a=inactive') ||
          line.startsWith('a=ssrc:') ||
          line.startsWith('a=mid:') ||
          line.startsWith('a=msid:')) {
        _log('[HOLLOW-SDP-DUMP] $label: $line');
      }
    }
    _log('[HOLLOW-SDP-DUMP] === END $label ===');
  }

  /// Constrains the transceiver carrying [trackId] to VP8 only, plus
  /// rtx/red/ulpfec. VP8 is software on every platform and is what
  /// negotiation picks anyway; anything stronger in the offer only exists to
  /// break receivers. H.265/AV1 payload types kill the iOS answerer outright,
  /// and even H264/VP9 entries make iOS's FIRST call fail applying its own
  /// answer while its hardware codec path is cold. Also covers Apple's H.264
  /// profile not decoding on Windows.
  /// The rung the camera sender is currently held to. Kept so a sender built
  /// later in the call inherits the ladder position instead of springing back
  /// to full quality on a link that has already proved it cannot carry it.
  VideoRung _videoRung = cameraStartRung(kCameraLadder);

  VideoRung get videoRung => _videoRung;

  /// Holds the outbound camera to [rung], returning whether the sender
  /// accepted it. A live `setParameters` on a negotiated sender is the one
  /// path the spec guarantees.
  ///
  /// [VideoRung.paused] deactivates the encoding rather than removing the
  /// track: the transceiver, its SFrame cryptor and the negotiated m-line all
  /// stay in place, so coming back up is another `setParameters` rather than
  /// a renegotiation on a link that is already struggling.
  Future<bool> applyVideoRung(VideoRung rung) async {
    _videoRung = rung;
    final pc = _pc;
    if (pc == null) return false;
    try {
      final senders = await pc.getSenders();
      // A newer rung asked for meanwhile is the one to hold.
      rung = _videoRung;
      for (final sender in senders) {
        if (sender.track?.kind != 'video') continue;
        final params = sender.parameters;
        final encodings = params.encodings;
        if (encodings == null || encodings.isEmpty) {
          // Nothing negotiated yet; the rung is remembered above and applied
          // by the next call, once the sender has an encoding to hold.
          return false;
        }
        for (final e in encodings) {
          e.active = !rung.isPaused;
          e.maxBitrate = rung.isPaused ? null : rung.maxBitrateBps;
          e.maxFramerate = rung.maxFramerate;
          e.scaleResolutionDownBy = rung.scaleDownBy;
        }
        // Faces stay legible longer when the frame rate goes before the
        // resolution, which is the opposite of what a screen share wants.
        params.degradationPreference =
            RTCDegradationPreference.MAINTAIN_RESOLUTION;
        final ok = await sender.setParameters(params);
        _log('[HOLLOW-VOICE] Video rung "${rung.label}" '
            '(scale=${rung.scaleDownBy} '
            'max=${(rung.maxBitrateBps / 1000).round()}kbps '
            'fps=${rung.maxFramerate}) accepted=$ok');
        return ok;
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] applyVideoRung failed: $e');
    }
    return false;
  }

  Future<void> _constrainCameraCodecs(String trackId) async {
    if (_pc == null) return;
    try {
      final (safe, all) = await _vp8VideoCodecs();
      if (safe.isEmpty) return;
      final transceivers = await _pc!.getTransceivers();
      for (final t in transceivers) {
        if (t.sender.track?.id == trackId) {
          await t.setCodecPreferences(safe);
          _log('[HOLLOW-VOICE] Constrained camera codecs for track $trackId '
              '(${safe.length}/${all.length} kept)');
          return;
        }
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] _constrainCameraCodecs failed: $e');
    }
  }

  /// VP8 plus rtx/red/ulpfec, and every video codec we could send.
  Future<(List<RTCRtpCodecCapability>, List<RTCRtpCodecCapability>)>
      _vp8VideoCodecs() async {
    final caps = await getRtpSenderCapabilities('video');
    final all = caps.codecs ?? const <RTCRtpCodecCapability>[];
    bool mimeIs(RTCRtpCodecCapability c, String name) =>
        c.mimeType.toLowerCase() == 'video/$name';
    return (
      [
        ...all.where((c) => mimeIs(c, 'vp8')),
        ...all.where(
            (c) => mimeIs(c, 'rtx') || mimeIs(c, 'red') || mimeIs(c, 'ulpfec')),
      ],
      all,
    );
  }

  /// Every video section of a re-offer, VP8 only. A section the far side's
  /// camera created never passed [_constrainCameraCodecs] here, so a re-offer
  /// would put our whole codec list on it, H.265 and AV1 included, which an
  /// iOS answerer fails to apply.
  Future<void> _offerVideoAsVp8Only(RTCPeerConnection pc) async {
    final List<RTCRtpCodecCapability> safe;
    final List<RTCRtpTransceiver> transceivers;
    try {
      (safe, _) = await _vp8VideoCodecs();
      if (safe.isEmpty) return;
      transceivers = await pc.getTransceivers();
    } catch (e) {
      _log('[HOLLOW-VOICE] Video codec narrowing before a re-offer failed: $e');
      return;
    }
    // One transceiver at a time: a stopped one throws, and the rest must
    // still leave VP8-only.
    for (final t in transceivers) {
      if (t.stoped) continue;
      try {
        if (t.receiver.track?.kind == 'video' ||
            t.sender.track?.kind == 'video') {
          await t.setCodecPreferences(safe);
        }
      } catch (e) {
        _log('[HOLLOW-VOICE] Video codec narrowing skipped a transceiver: $e');
      }
    }
  }
}

/// The ICE username fragment carried by [sdp], or null when there is none.
///
/// A change between two remote descriptions IS an ICE restart, on both sides:
/// per RFC 8445 the answerer must generate fresh credentials to answer one.
/// That is the signal SFrame has to be re-asserted on, because an ICE restart
/// rebuilds the transport while keeping the SSRC and msid, so nothing else in
/// the stack announces it. Deliberately the FIRST occurrence: with BUNDLE
/// every media section carries the same credentials.
String? iceUfragOf(String sdp) =>
    RegExp(r'^a=ice-ufrag:(\S+)', multiLine: true).firstMatch(sdp)?.group(1);

/// Default ICE servers (STUN only — used if no config injected).
Map<String, dynamic> _defaultIceServers({String domain = 'relay.anonlisten.com'}) => {
  'iceServers': [
    {'urls': 'stun:$domain:3478'},
  ],
};
