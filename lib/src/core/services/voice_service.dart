import 'dart:async';
import 'dart:convert';
import 'dart:io' show Platform;
import 'dart:typed_data';

import 'package:flutter/foundation.dart' show visibleForTesting;
import 'package:flutter_webrtc/flutter_webrtc.dart';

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
  /// Serializes [toggleVideo] so two `getUserMedia` calls cannot overlap on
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
    if (callId != null) _activeCallId = callId;
    if (localStream != null) _localStream = localStream;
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

  /// Creates the initial SDP offer for a DM call. Audio is always captured,
  /// the camera only when [withVideo]: an audio-only call deliberately does
  /// NOT pre-add a video transceiver, so a later [toggleVideo] creates a fresh
  /// one and the remote `onTrack` fires reliably.
  ///
  /// Media is captured BEFORE the peer connection exists, so ICE gathering
  /// starts with tracks already available and the PC-to-offer window stays
  /// under about 15 ms.
  Future<String> createOffer(
    String peerId,
    String callId, {
    bool withVideo = false,
  }) async {
    _log('[HOLLOW-VOICE] Creating offer for $peerId call=$callId withVideo=$withVideo');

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
      if (withVideo) {
        await _captureLocalVideo(build);
        _checkBuild(build);
        CallSetupTrace.markCurrent(CallSetupTrace.kGumVideo);
      }

      await _initPeerConnection(build, peerId, callId);
      CallSetupTrace.markCurrent(CallSetupTrace.kPc);
      await _addLocalAudioTracks();
      _checkBuild(build);

      if (withVideo && _localVideoStream != null) {
        await _addLocalVideoTracks();
        _checkBuild(build);
        _isVideoEnabled = true;
        await _initLocalRenderer(build);
      }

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
  /// The camera is captured only when [withVideo]; with a video m-line and no
  /// camera libwebrtc answers `a=recvonly`, which still carries RTP one way.
  ///
  /// Media is captured BEFORE the peer connection is created (see
  /// createOffer).
  Future<String> handleOffer(
    String peerId,
    String callId,
    String sdp, {
    bool withVideo = false,
  }) async {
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
      if (withVideo) {
        await _captureLocalVideo(build);
        _checkBuild(build);
        CallSetupTrace.markCurrent(CallSetupTrace.kGumVideo);
      }

      await _initPeerConnection(build, peerId, callId);
      CallSetupTrace.markCurrent(CallSetupTrace.kPc);
      await _addLocalAudioTracks();
      _checkBuild(build);

      if (withVideo && _localVideoStream != null) {
        await _addLocalVideoTracks();
        _checkBuild(build);
        _isVideoEnabled = true;
        await _initLocalRenderer(build);
      }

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
    await _offerStep(pc, seq, _audioGuard(pc).setLocal(offer));

    _log('[HOLLOW-VOICE] Renegotiation offer created, SDP length=${offer.sdp?.length}');
    _dumpSdp('RENEG-OFFER-OUT', offer.sdp!);
    return _outgoingSdp(offer.sdp!);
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
        await _audioGuard(pc).setLocal(answer);
      } finally {
        _applyingRemote[pc] = (_applyingRemote[pc] ?? 1) - 1;
      }
      if (peerVoiceLost) _watchPeerVoice(pc);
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
    audioTracks.first.enabled = !_isMuted;
    // Freeze the capture processor's dynamic servo while muted: the APM keeps
    // processing real mic input with the track disabled, and adapting to room
    // bleed buries the voice on unmute.
    Helper.setCaptureMuted(_isMuted).catchError((_) {});
    _log('[HOLLOW-VOICE] Mute set: $_isMuted');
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

  /// Toggles the camera and returns the new state.
  ///
  /// Every enable creates a fresh transceiver and every disable removes it:
  /// the receiver-side `replaceTrack` reuse pattern fails silently on
  /// libwebrtc Windows, where the renderer stays bound to a stale muted track
  /// and never recovers when sender RTP resumes. The caller must trigger an
  /// SDP renegotiation after a successful return.
  ///
  /// Serialized so concurrent toggles cannot open two V4L2 capturers at once
  /// (see [_videoToggleLock]).
  Future<bool> toggleVideo() async {
    final prev = _videoToggleLock;
    final completer = Completer<void>();
    _videoToggleLock = completer.future;
    try {
      // Wait for any in-flight toggle to finish before we touch the camera.
      try {
        await prev;
      } catch (_) {}
      return await _toggleVideoInner();
    } finally {
      completer.complete();
    }
  }

  Future<bool> _toggleVideoInner() async {
    if (_pc == null) return false;
    final build = _build;

    // LINUX: the prebuilt V4L2 capturer's StopCapture() does NOT join its
    // CaptureThread, so any close-then-reopen of /dev/video* races the
    // RaceChecker and ABORTS the process, and a timed settle proved
    // insufficient on real hardware. So the device is opened ONCE on the
    // first enable and toggled purely via `track.enabled`, torn down at
    // endCall where nothing reopens. The tradeoff is a camera LED that may
    // stay lit while "off"; Windows and macOS keep addTrack/removeTrack.
    if (Platform.isLinux) {
      return await _toggleVideoLinux(build);
    }

    if (_isVideoEnabled) {
      await _disableVideoDesktop();
    } else if (!await _enableVideoDesktop(build)) {
      return false;
    }
    return _isVideoEnabled;
  }

  /// Desktop video-disable branch of [toggleVideo].
  Future<void> _disableVideoDesktop() async {
    // removeTrack, not replaceTrack(null): the section goes send-free at the
    // next renegotiation, which the remote reads as "no more video", and that
    // offer judges and stops it like a retired mic's (a sender that once sent
    // is never reused, so each toggle would leave one more for good).
    try {
      final pc = _pc!;
      final senders = await pc.getSenders();
      for (final s in senders) {
        if (s.track?.kind == 'video') {
          _sectionBook(pc).retired.add(s.senderId);
          await pc.removeTrack(s);
          _log('[HOLLOW-VOICE] toggleVideo: removed video sender');
          break;
        }
      }
      final peerId = _activePeerId;
      if (peerId != null) {
        await _frameCryptor?.disableSender(peerId, kind: 'video');
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] toggleVideo: removeTrack failed: $e');
    }

    // Stop & dispose the camera stream (turns off the camera light).
    if (_localVideoStream != null) {
      await _stopTracksAndDispose(_localVideoStream!);
      _localVideoStream = null;
    }

    if (_localRenderer != null) {
      _localRenderer!.srcObject = null;
      await _localRenderer!.dispose();
      _localRenderer = null;
    }

    _isVideoEnabled = false;
    _log('[HOLLOW-VOICE] Video disabled, camera released');
  }

  /// Desktop video-enable branch of [toggleVideo]. False when capture fails
  /// or no camera is available.
  Future<bool> _enableVideoDesktop(int build) async {
    // addTrack a brand new sender: a fresh transceiver with a fresh ssrc, so
    // the remote gets a new onTrack event and builds a new renderer.
    _log('[HOLLOW-VOICE] Capturing camera for video enable');
    try {
      final constraints = _videoCaptureConstraints(preferredCameraDeviceId);
      // Clean up any stream leaked by a previous failed enable.
      if (_localVideoStream != null) {
        await _stopTracksAndDispose(_localVideoStream!);
        _localVideoStream = null;
      }
      _localVideoStream = await _capture(build, constraints);
      _capturedCameraDeviceId = preferredCameraDeviceId;
      final videoTracks = _localVideoStream!.getVideoTracks();
      if (videoTracks.isEmpty) {
        _log('[HOLLOW-VOICE] No camera available');
        await _localVideoStream!.dispose();
        _localVideoStream = null;
        return false;
      }
      final videoTrack = videoTracks.first;

      await _pc!.addTrack(videoTrack, _localVideoStream!);
      _log('[HOLLOW-VOICE] toggleVideo: added new video track via addTrack');
      // Before the renegotiation that lets its first frame out.
      await _bindSframeVideoSender(fresh: true);

      // Constrain the offer to universal codecs (VP8 first): desktop builds
      // otherwise advertise H.265/AV1 payload types that break the iOS
      // answerer, and Apple's H.264 profile does not decode on Windows.
      if (videoTrack.id != null) {
        await _constrainCameraCodecs(videoTrack.id!);
      }

      // Hold the fresh sender to whatever rung this call has fallen to.
      // Best-effort: the sender is not negotiated yet and a pre-negotiation
      // setParameters is dropped natively, so the sampler re-asserts it.
      await applyVideoRung(_videoRung);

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

  /// Linux video toggle that NEVER closes the V4L2 device, which would race
  /// the libwebrtc CaptureThread into an abort. The camera opens ONCE on the
  /// first enable and is paused via `enabled` thereafter; the device is
  /// released only at endCall.
  Future<bool> _toggleVideoLinux(int build) async {
    if (_isVideoEnabled) {
      // Pause frames WITHOUT stopping the track or closing the device; keep
      // the sender and the m-line in place.
      final track = _localVideoStream?.getVideoTracks().firstOrNull;
      if (track != null) track.enabled = false;
      _isVideoEnabled = false;
      // Drop the self-preview so the UI shows no frozen last frame. The
      // capture stream stays alive.
      if (_localRenderer != null) {
        _localRenderer!.srcObject = null;
        await _localRenderer!.dispose();
        _localRenderer = null;
      }
      _log('[HOLLOW-VOICE] Video paused (Linux: device kept open)');
      return false;
    }

    try {
      if (_localVideoStream != null) {
        // Camera already open from a prior enable this call — just resume frames.
        final track = _localVideoStream!.getVideoTracks().firstOrNull;
        if (track != null) {
          track.enabled = true;
          _isVideoEnabled = true;
          // Make sure the local preview is showing again.
          await _initLocalRenderer(build);
          _log('[HOLLOW-VOICE] Video resumed (Linux: reused open device)');
          _scheduleVideoStatsProbes('send');
          return true;
        }
        // Track somehow gone — fall through to a fresh capture.
        await _localVideoStream!.dispose();
        _localVideoStream = null;
      }

      // First enable of the call: open the device ONCE.
      final constraints = _videoCaptureConstraints(preferredCameraDeviceId,
          useFacingFallback: false);
      _localVideoStream = await _capture(build, constraints);
      _capturedCameraDeviceId = preferredCameraDeviceId;
      final videoTracks = _localVideoStream!.getVideoTracks();
      if (videoTracks.isEmpty) {
        _log('[HOLLOW-VOICE] No camera available');
        await _localVideoStream!.dispose();
        _localVideoStream = null;
        return false;
      }
      final videoTrack = videoTracks.first;
      await _pc!.addTrack(videoTrack, _localVideoStream!);
      _log('[HOLLOW-VOICE] toggleVideo: opened camera + added track (Linux)');
      await _bindSframeVideoSender(fresh: true);
      if (videoTrack.id != null) {
        await _constrainCameraCodecs(videoTrack.id!);
      }
      await applyVideoRung(_videoRung);
      _checkBuild(build);
      _isVideoEnabled = true;
      await _initLocalRenderer(build);
      _log('[HOLLOW-VOICE] Video enabled, camera active');
      _scheduleVideoStatsProbes('send');
      return true;
    } catch (e) {
      _log('[HOLLOW-VOICE] Failed to capture camera (Linux): $e');
      return false;
    }
  }

  /// Stops every track on [stream], then disposes it. Callers wrap this in
  /// their own try/catch where failures must be swallowed or logged.
  Future<void> _stopTracksAndDispose(MediaStream stream) async {
    for (final t in stream.getTracks()) {
      await t.stop();
    }
    await stream.dispose();
  }

  /// Builds getUserMedia constraints for a camera capture. flutter_webrtc
  /// native uses 'sourceId' in the optional array; 'deviceId' is ignored by
  /// GetUserVideo(). With [useFacingFallback] and no device id, facingMode
  /// picks front or back; the Linux toggle path omits it entirely.
  Map<String, dynamic> _videoCaptureConstraints(String? deviceId,
      {bool useFacingFallback = true}) {
    final videoConstraints = <String, dynamic>{
      'width': {'ideal': 640},
      'height': {'ideal': 480},
      'frameRate': {'ideal': 30},
    };
    if (deviceId != null) {
      videoConstraints['optional'] = [
        {'sourceId': deviceId}
      ];
    } else if (useFacingFallback) {
      videoConstraints['facingMode'] =
          _useFrontCamera ? 'user' : 'environment';
    }
    return {'audio': false, 'video': videoConstraints};
  }

  /// Local camera facing (true = front); the UI mirrors only the front one.
  bool get useFrontCamera => _useFrontCamera;

  /// Switches front/back camera and returns the new facing from the NATIVE
  /// side: with more than two cameras a blind toggle drifts out of sync.
  Future<bool> switchCamera() async {
    if (!_isVideoEnabled || _localVideoStream == null) return _useFrontCamera;
    final videoTracks = _localVideoStream!.getVideoTracks();
    if (videoTracks.isEmpty) return _useFrontCamera;
    _useFrontCamera = await Helper.switchCamera(videoTracks.first);
    _log('[HOLLOW-VOICE] Camera switched, front=$_useFrontCamera');
    return _useFrontCamera;
  }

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
    final run = _micSwapLock.then((_) => _recaptureMicNow(deviceId, seq));
    _micSwapLock = _releasedAfter(run, 're-capture');
    return run;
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
    _capturedAudioInputDeviceId = deviceId;

    // Re-assert the capture chain (process-global, but defensive).
    try {
      await VoiceChainNative.apply(voiceChain);
      await InputGate.reapply();
    } catch (_) {}

    await _rebindSframeSenderTo(newTrack);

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
  /// NEVER replaceTrack, which fails silently on Windows libwebrtc. On
  /// failure, or once [superseded] (checked after every native step, which
  /// the newer swap's steps queue behind), the new capture is released and
  /// false is returned.
  Future<bool> _swapAudioSender(MediaStreamTrack newTrack,
      MediaStream newStream, bool Function() superseded) async {
    Future<bool> release() async {
      try {
        await newTrack.stop();
        await newStream.dispose();
      } catch (_) {}
      return false;
    }

    try {
      final pc = _pc!;
      final senders = await pc.getSenders();
      if (superseded()) return await release();
      for (final s in senders) {
        if (s.track?.kind == 'audio') {
          // Judged and stopped at the caller's offer (mic_swap.dart).
          _sectionBook(pc).retired.add(s.senderId);
          await pc.removeTrack(s);
          break;
        }
      }
      if (superseded()) return await release();
      final mine = await pc.addTrack(newTrack, newStream);
      if (superseded()) {
        // The newer swap may have read the call before our sender landed.
        await pc.removeTrack(mine);
        return await release();
      }
      return true;
    } catch (e) {
      _log('[HOLLOW-VOICE] Mic switch: sender swap failed: $e');
      return release();
    }
  }

  /// Re-binds SFrame to the NEW audio sender. enableForSender is idempotent
  /// per (peer, kind), so the cryptor bound to the removed sender must be
  /// dropped first or the new track is never encrypted.
  Future<void> _rebindSframeSenderTo(MediaStreamTrack newTrack) async {
    if (_frameCryptor == null ||
        !_frameCryptor!.isEnabled ||
        _activePeerId == null) {
      return;
    }
    try {
      await _frameCryptor!.disableSender(_activePeerId!);
      final senders = await _pc!.getSenders();
      for (final sender in senders) {
        if (sender.track?.id == newTrack.id) {
          await _frameCryptor!.enableForSender(_activePeerId!, sender);
          break;
        }
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] Mic switch: SFrame re-bind failed: $e');
    }
  }

  /// Live mid-call camera device switch. NO-OP on Linux, where the V4L2
  /// device must never be closed mid-call, so the new device applies on the
  /// next call. True when a swap happened, and the caller MUST then send a
  /// renegotiation offer.
  Future<bool> setCameraDevice(String? deviceId) async {
    preferredCameraDeviceId = deviceId;
    if (_pc == null || !_isVideoEnabled) return false; // next enable uses it
    if (Platform.isLinux) return false;
    if (_capturedCameraDeviceId == deviceId) return false;

    final prev = _videoToggleLock;
    final completer = Completer<void>();
    _videoToggleLock = completer.future;
    try {
      try {
        await prev;
      } catch (_) {}
      return await _switchCameraDeviceLocked(deviceId);
    } finally {
      completer.complete();
    }
  }

  /// Body of [setCameraDevice], run under [_videoToggleLock].
  Future<bool> _switchCameraDeviceLocked(String? deviceId) async {
    if (_pc == null || !_isVideoEnabled) return false;
    final build = _build;

    // Capture the NEW camera first — on failure keep the old one.
    MediaStream newStream;
    try {
      newStream = await _capture(build, _videoCaptureConstraints(deviceId));
    } catch (e) {
      _log('[HOLLOW-VOICE] Camera switch: getUserMedia failed: $e');
      return false;
    }
    final videoTracks = newStream.getVideoTracks();
    if (videoTracks.isEmpty) {
      await newStream.dispose();
      return false;
    }
    final newTrack = videoTracks.first;

    if (!await _swapVideoSender(newTrack, newStream)) return false;
    if (build != _build) {
      try {
        await _stopTracksAndDispose(newStream);
      } catch (_) {}
      return false;
    }

    final oldStream = _localVideoStream;
    _localVideoStream = newStream;
    _capturedCameraDeviceId = deviceId;

    try {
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

  /// Swaps the PC's video sender to [newTrack] via removeTrack + addTrack,
  /// then re-applies the codec constraint. On failure the new capture is
  /// released and false is returned.
  Future<bool> _swapVideoSender(
      MediaStreamTrack newTrack, MediaStream newStream) async {
    try {
      final pc = _pc!;
      final senders = await pc.getSenders();
      for (final sender in senders) {
        if (sender.track?.kind == 'video') {
          _sectionBook(pc).retired.add(sender.senderId);
          await pc.removeTrack(sender);
          break;
        }
      }
      await pc.addTrack(newTrack, newStream);
      // Same VP8-first constraint as every camera enable (iOS answerer).
      if (newTrack.id != null) {
        await _constrainCameraCodecs(newTrack.id!);
      }
      await _bindSframeVideoSender(fresh: true);
      return true;
    } catch (e) {
      _log('[HOLLOW-VOICE] Camera switch: sender swap failed: $e');
      try {
        await newTrack.stop();
        await newStream.dispose();
      } catch (_) {}
      return false;
    }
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
    _cryptorInited = false;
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
    final run = _micSwapLock.then((_) => _healLostMic(pc));
    _micSwapLock = _releasedAfter(run, 'heal');
  }

  /// The peer stopped the section our mic or camera rides: that track goes on
  /// a fresh sender and the call owner offers again; past its budget the
  /// media session is rebuilt instead.
  Future<void> _healLostMic(RTCPeerConnection pc) async {
    final mic = await _healLostTrack(pc, 'audio');
    final camera = await _healLostTrack(pc, 'video');
    if (mic || camera) onMicResent?.call();
  }

  Future<bool> _healLostTrack(RTCPeerConnection pc, String kind) async {
    final audio = kind == 'audio';
    if (!audio && !_isVideoEnabled) return false;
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
      await pc.addTrack(tracks.first, stream);
    } catch (e) {
      _log('[HOLLOW-VOICE] Re-adding the $what failed: $e');
      onMediaRebuildWanted?.call();
      return false;
    }
    if (audio) {
      await _rebindSframeSenderTo(tracks.first);
    } else {
      await _bindSframeVideoSender(fresh: true);
      if (tracks.first.id != null) await _constrainCameraCodecs(tracks.first.id!);
    }
    return true;
  }

  /// Fired (throttled) when a cryptor reports a sustained failure state: the
  /// provider re-applies the call key. The DM key is static, so a failure is
  /// almost always a wedged binding or a lost key apply.
  void Function()? onSframeHealNeeded;
  DateTime? _lastSframeHealPing;
  bool _cryptorInited = false;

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

    _frameCryptor ??= FrameCryptorService(factory: debugCryptorFactory);
    if (!_cryptorInited) {
      _cryptorInited = true;
      await _frameCryptor!.init(sharedKey: true);
      _frameCryptor!.onCryptorStateChanged =
          (participantId, kind, isReceiver, st) {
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
    _audioGuard(_pc!).attach();
    // rotateKey, not setSharedKey: it also updates the key index on existing
    // cryptors, so a re-keyed call never leaves one pointed at a stale index.
    await _frameCryptor!.rotateKey(0, key);

    try {
      final senders = await _pc!.getSenders();
      for (final sender in senders) {
        if (sender.track?.kind == 'audio') {
          await _frameCryptor!.enableForSender(peerId, sender);
          break;
        }
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] Failed to enable SFrame sender: $e');
    }

    try {
      final voice = await _audioGuard(_pc!)
          .voiceToOpen(_frameCryptor!.boundReceiver(peerId));
      if (voice != null) {
        await _frameCryptor!.enableForReceiver(peerId, voice);
      }
    } catch (e) {
      _log('[HOLLOW-VOICE] Failed to enable SFrame receiver: $e');
    }
    await _bindSframeVideoSender();
    await _bindSframeVideoReceiver(null);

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

  /// Re-asserts SFrame after the ICE transport was rebuilt underneath us.
  ///
  /// An ICE restart keeps the same SSRC and msid, so no new transceiver
  /// appears, `onTrack` never fires and the ordinary rebind path is never
  /// reached; the cryptor is detached rather than FAILING, so the heal ping
  /// does not fire either, and a recovered call came back as pure noise.
  /// Cryptors are idempotent per (peer, kind), so the binding has to be
  /// DROPPED first, which is why this is a ladder and not a call.
  ///
  /// NOT run on every renegotiation: disableSender disposes the cryptor, and
  /// between the drop and the re-enable outbound frames carry no SFrame
  /// layer, which on the forwarder lane is exactly what SFrame defends
  /// against. A camera toggle does not rebuild the transport and does not
  /// need this.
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

    _log('[HOLLOW-VOICE] Transport rebuilt — re-asserting SFrame on both '
        'directions');
    try {
      RTCRtpSender? outbound;
      final senders = await _pc?.getSenders() ?? const <RTCRtpSender>[];
      for (final sender in senders) {
        if (sender.track?.kind == 'audio') {
          outbound = sender;
          break;
        }
      }

      final receivers = await _pc?.getReceivers() ?? const <RTCRtpReceiver>[];
      final pc = _pc;
      final inbound = pc == null
          ? null
          : await _audioGuard(pc).voiceToOpen(fc.boundReceiver(peerId));

      // WHICH objects we bound to, not just that we bound: a re-assert that
      // reports success and still decrypts to noise is almost always bound
      // to a stale transceiver, and without the ids that is unanswerable
      // from a log.
      final audioSenders =
          senders.where((x) => x.track?.kind == 'audio').length;
      final audioReceivers =
          receivers.where((x) => x.track?.kind == 'audio').length;
      _log('[HOLLOW-VOICE] SFrame re-assert targets: '
          'senders=$audioSenders receivers=$audioReceivers '
          'sendTrack=${outbound?.track?.id} recv=${inbound?.receiverId} '
          'recvMuted=${inbound?.track?.muted}');

      // One atomic ladder, not five separate mutations: the heal ping and a
      // device switch can both be touching these cryptors at the same moment.
      await fc.reassert(peerId: peerId, sender: outbound, receiver: inbound);
      RTCRtpSender? camOut;
      for (final sender in senders) {
        if (sender.track?.kind == 'video') camOut = sender;
      }
      final camIn = pc == null ? null : await _cameraToOpen(pc);
      if (camOut != null || camIn != null) {
        await fc.reassert(
            peerId: peerId, sender: camOut, receiver: camIn, kind: 'video');
      }
      _log('[HOLLOW-VOICE] SFrame re-asserted after transport rebuild');
    } catch (e) {
      _log('[HOLLOW-VOICE] SFrame re-assert failed: $e');
    }
  }

  /// Puts the camera's SFrame cryptor on its CURRENT sender (each enable or
  /// device switch adds a new one), or drops it when the camera is off.
  /// [fresh]: the caller just added it, whose id can repeat the replaced
  /// sender's (libwebrtc names a sender after its track).
  Future<void> _bindSframeVideoSender({bool fresh = false}) async {
    final peerId = _activePeerId;
    final fc = _frameCryptor;
    final pc = _pc;
    if (peerId == null || fc == null || pc == null || !fc.isEnabled) return;
    try {
      RTCRtpSender? live;
      for (final s in await pc.getSenders()) {
        if (s.track?.kind == 'video') live = s;
      }
      if (live == null) {
        await fc.disableSender(peerId, kind: 'video');
        return;
      }
      await fc.rebindSender(peerId, live, kind: 'video', fresh: fresh);
      _log('[HOLLOW-VOICE] SFrame on the camera sender ${live.senderId}');
    } catch (e) {
      _log('[HOLLOW-VOICE] SFrame camera sender bind failed: $e');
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

    final pc = await createPeerConnection(config);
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
  Future<void> _addLocalAudioTracks() async {
    if (_localStream == null || _pc == null) return;
    for (final track in _localStream!.getAudioTracks()) {
      await _pc!.addTrack(track, _localStream!);
    }
  }

  // Private: video

  /// Captures camera video into [_localVideoStream] BEFORE the peer
  /// connection, the same pre-capture pattern as audio. Initial call setup
  /// only; a mid-call enable goes through [toggleVideo].
  Future<void> _captureLocalVideo(int build) async {
    _log('[HOLLOW-VOICE] Capturing camera (front=$_useFrontCamera, '
        'preferred=${preferredCameraDeviceId ?? "default"})');
    final constraints = _videoCaptureConstraints(preferredCameraDeviceId);

    try {
      _localVideoStream = await _capture(build, constraints);
      _capturedCameraDeviceId = preferredCameraDeviceId;
      final videoTracks = _localVideoStream!.getVideoTracks();
      if (videoTracks.isEmpty) {
        _log('[HOLLOW-VOICE] No video tracks — camera not available');
        await _localVideoStream!.dispose();
        _localVideoStream = null;
        return;
      }
      _log('[HOLLOW-VOICE] Got camera track: ${videoTracks.first.id}');
    } catch (e) {
      _log('[HOLLOW-VOICE] Failed to capture camera: $e');
    }
  }

  /// Adds pre-captured video tracks BEFORE the offer is created, so the codec
  /// constraint shapes the initial m-line too.
  Future<void> _addLocalVideoTracks() async {
    if (_localVideoStream == null || _pc == null) return;
    for (final track in _localVideoStream!.getVideoTracks()) {
      await _pc!.addTrack(track, _localVideoStream!);
      if (track.id != null) {
        await _constrainCameraCodecs(track.id!);
      }
    }
    await _bindSframeVideoSender(fresh: true);
    _log('[HOLLOW-VOICE] Added video track via addTrack');
  }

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
  VideoRung _videoRung = kCameraLadder.first;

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
