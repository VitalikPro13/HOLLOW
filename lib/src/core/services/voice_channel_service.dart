import 'dart:async';
import 'dart:convert';
import 'dart:io' show Platform;
import 'dart:typed_data';

import 'package:flutter/foundation.dart' show visibleForTesting;
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/core/services/camera_lane.dart';
import 'package:hollow/src/core/services/camera_open.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/camera_sframe.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/gossip_forward.dart';
import 'package:hollow/src/core/services/input_gate.dart';
import 'package:hollow/src/core/services/voice_chain_native.dart';
import 'package:hollow/src/core/voice/voice_chain_settings.dart';
import 'package:hollow/src/core/services/ice_privacy.dart';
import 'package:hollow/src/core/services/ice_repair.dart';
import 'package:hollow/src/core/providers/link_health_provider.dart';
import 'package:hollow/src/core/services/ice_route_probe.dart';
import 'package:hollow/src/core/services/link_resilience.dart';
import 'package:hollow/src/core/services/link_watchdog.dart';
import 'package:hollow/src/core/services/video_quality_ladder.dart';
import 'package:hollow/src/core/services/video_receiver_in_use.dart';
import 'package:hollow/src/core/services/remote_audio_guard.dart';
import 'package:hollow/src/core/services/local_meter_loopback.dart';
import 'package:hollow/src/core/services/call_delay.dart';
import 'package:hollow/src/core/services/local_speaking_detector.dart';
import 'mic_seal.dart';
import 'package:hollow/src/core/services/mic_swap.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/sdp_sections.dart';
import 'package:hollow/src/core/services/voice_redirect_arm.dart';
import 'package:hollow/src/core/providers/voice_level_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/core/services/pending_ice_queue.dart';
import 'package:hollow/src/core/services/setup_failure_grace.dart';

void _vcLog(String msg) {
  network_api.logFromDart(message: msg);
}

/// Manages WebRTC peer connections for voice channel mesh audio.
///
/// One RTCPeerConnection per participant, over a single shared capture. SDP
/// and ICE ride MLS-encrypted targeted messages.
class VoiceChannelService {
  static const int maxVoicePcs = 15;

  final String localPeerId;
  Map<String, dynamic> iceServers;

  final Map<String, RTCPeerConnection> _peerConnections = {};

  /// Pending ICE candidates per peer (received before remote description set).
  final Map<String, List<RTCIceCandidate>> _pendingCandidates = {};

  final Map<String, bool> _remoteDescSet = {};

  /// Guards concurrent connectToPeer calls for the same peer. The join
  /// announcement arrives TWICE by design (MLS broadcast plus plaintext
  /// member fan) and `_peerConnections[peerId]` is only set after the native
  /// createPeerConnection await, so without this reservation the duplicate
  /// event tears the first PC down mid-negotiation and leaves the offerer
  /// paired with a stale answer: a dead mic until the next renegotiation.
  final Set<String> _connecting = {};

  /// Shared local audio stream (captured once, added to all PCs).
  MediaStream? _localAudioStream;
  bool _isMuted = false;

  String? _serverId;
  String? _channelId;

  /// Audio quality settings (default: voice preset).
  int opusBitrate = 96000;
  bool opusStereo = false;

  String? preferredAudioInputDeviceId;
  String? preferredAudioOutputDeviceId;
  String? preferredCameraDeviceId;

  /// The voice chain's settings; see the twin field in voice_service.
  VoiceChainSettings voiceChain = VoiceChainSettings.defaults;

  /// TRUE when the chain's noise suppression cannot run here and WebRTC's
  /// own NS was re-enabled in the capture constraints as the fallback.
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

  /// VAD: set of currently speaking peer IDs (updated every 200ms).
  final Set<String> _speakingPeers = {};
  Timer? _vadTimer;
  /// Previous totalAudioEnergy per peer for delta calculation.
  final Map<String, double> _prevEnergy = {};

  /// Are WE talking? Kept OUT of [_speakingPeers] deliberately: that set is
  /// keyed by routable device ids while the UI holds master ids, so "are we
  /// in the set" was never a reliable question.
  bool _localSpeaking = false;

  /// Callback when speaking state changes: the REMOTE peers currently
  /// speaking, and whether WE are.
  void Function(Set<String> speakingPeers, bool localSpeaking)?
      onSpeakingChanged;

  /// Voice levels 0..1 on every poll: remote peers by DEVICE id from
  /// inbound-rtp, ours from the capture meter. Empty and 0 once it stops.
  void Function(Map<String, double> remote, double local)? onLevels;

  /// Remote levels read by the current poll, by peer.
  final Map<String, double> _remoteLevels = {};

  /// The level poll's period; [setPollInterval] changes it mid-call.
  Duration pollInterval = kVoicePollNormal;

  /// Gossip mode: if true, only connect to gossipNeighbors (not all participants).
  bool get gossipMode => _gossipMode;
  set gossipMode(bool on) {
    _gossipMode = on;
    _scheduleWants();
    unawaited(_forwardGossipSources());
  }

  bool _gossipMode = false;

  Set<String> get gossipNeighbors => _gossipNeighbors;
  set gossipNeighbors(Set<String> ids) {
    _gossipNeighbors = ids;
    _scheduleWants();
  }

  Set<String> _gossipNeighbors = {};

  /// Everyone in our voice channel, ourselves excluded; the provider owns it.
  Set<String> Function()? channelMembers;

  /// Gossip: the origins each leg asked us to forward to it.
  final Map<String, Set<String>> _fwdWanted = {};

  /// Gossip: the origins we last asked each leg to forward to us.
  final Map<String, Set<String>> _wantSent = {};

  Timer? _wantsTimer;

  /// Gossip: each neighbour we hold no live leg to, since when, and when we
  /// next reach for its leg.
  final Map<String, ({DateTime since, DateTime reachAt, int reaches})>
      _legAwaited = {};
  Timer? _legGraceTimer;

  late final ForwardRenegBatcher _fwdReneg =
      ForwardRenegBatcher(_renegotiateForwards);

  /// Serialises forward changes: two at once would add one track twice.
  Future<void> _fwdSync = Future<void>.value();

  /// Gossip: the voices we hear straight from their speaker, by origin; each
  /// goes, under SFrame only, to the legs that asked for it.
  final Map<String, (MediaStreamTrack, MediaStream)> _gossipSources = {};

  /// Gossip: the forwarded senders on each neighbour's leg, by track id.
  final Map<String, Map<String, ({String origin, RTCRtpSender sender})>>
      _fwdOut = {};

  /// Gossip: the forwarded voices on each forwarder's leg, track id to
  /// origin, as its SDP declares them.
  final Map<String, Map<String, String>> _fwdIn = {};

  /// Forwarded copies kept silent, by forwarder: their origin is heard
  /// directly or through an earlier copy. Keyed per leg, since a track id is
  /// whatever the sending peer writes and another leg may carry the same one.
  final Map<String, Set<String>> _fwdSilent = {};

  /// Whether [sender] carries a voice we forward for someone else.
  bool _isFwdSender(String peerId, RTCRtpSender sender) =>
      _fwdOut[peerId]?.containsKey(sender.track?.id) ?? false;

  /// Whether [receiver] carries a voice [peerId] forwards for someone else.
  bool _isFwdReceiver(String peerId, RTCRtpReceiver receiver) =>
      _fwdIn[peerId]?.containsKey(receiver.track?.id) ?? false;

  /// Whether a voice [forwarder] names a forward of [origin] is taken as one:
  /// only with forwarding on, for a member we asked THAT leg for and still
  /// hear on no leg of our own. Anything else is the forwarder's own voice, so
  /// a peer cannot slip its microphone past our volume, the speaking light or
  /// the silence we keep for a member heard directly.
  bool _acceptsForward(String forwarder, String origin) =>
      gossipForwardingEnabled &&
      origin != localPeerId &&
      origin != forwarder &&
      (_wantSent[forwarder]?.contains(origin) ?? false) &&
      !_linkWatch.containsKey(origin);

  /// The forwards [sdp] from [peerId] declares that we take as forwards.
  Map<String, String> _forwardsIn(String peerId, String sdp) {
    final pc = _peerConnections[peerId];
    if (!gossipForwardingEnabled || pc == null) return {};
    final named = _audioGuard(peerId, pc).withOurTrackIds(sdp);
    return {
      for (final e in forwardedTracksIn(named).entries)
        if (_acceptsForward(peerId, e.value)) e.key: e.value,
    };
  }

  /// What [sdp] must say before it goes to [peerId]: forwarded tracks under
  /// their origin's stream id. The SDP names a sender by its sender id, which
  /// is the track id only for a fresh transceiver: a forwarder without a mic
  /// sends on its leg's audio section, which keeps its own id.
  /// A relay-only leg (HOL-SEC-237) also sends no host or server-reflexive
  /// address.
  String _forPeer(String peerId, String sdp) {
    final marked = markForwardedTracks(markCameraSframe(sdp), {
      for (final e in (_fwdOut[peerId] ?? const {}).entries) ...{
        e.key: e.value.origin,
        e.value.sender.senderId: e.value.origin,
      },
    });
    return _relayOnlyLegs.contains(peerId)
        ? scrubSdpForRelayOnly(marked)
        : marked;
  }

  /// Each leg's config for its peer (`IceConfigNotifier.forPeer`), read when
  /// the leg is built: a mixed room gives every leg its own policy.
  /// [iceServers] only when unset.
  Map<String, dynamic> Function(String peerId)? iceConfigFor;

  /// Legs built relay-only: only relay candidates leave, and no ICE repair
  /// reaches for a direct pair.
  final Set<String> _relayOnlyLegs = {};

  /// Moves on every [rejudgeLegs]: a leg whose config was read before a move
  /// is built again from the new verdict before it is stored.
  int _legEpoch = 0;

  FrameCryptorService? frameCryptor;

  /// The native cryptor side a session builds on; tests hand in a fake.
  @visibleForTesting
  FrameCryptorFactory? debugCryptorFactory;

  /// Fired when our camera could not be sealed toward a peer and was taken
  /// off that leg: the camera goes off, never out in clear (HOL-SEC-276).
  void Function()? onCameraUnsealed;

  /// SFrame heal hook, fired on every cryptor state transition with the
  /// participant collapsed to the mesh peerId ('screen:X' becomes X). The
  /// provider runs the heal ladder off sustained failure states.
  void Function(String peerId, String kind, bool isReceiver,
      FrameCryptorState state)? onSframeCryptorState;

  // Camera (video) support

  /// Shared local camera stream (captured once, added to all PCs).
  MediaStream? _localVideoStream;
  bool _isCameraOn = false;

  /// Nobody looks at this phone ([setAway]).
  bool _away = false;

  /// Serializes startCamera/stopCamera so a rapid stop then start cannot open
  /// a new V4L2 capturer while the old one is still tearing down; libwebrtc's
  /// RaceChecker aborts on /dev/video0.
  Future<void> _cameraLock = Future<void>.value();
  bool _useFrontCamera = true;

  /// The saved camera choice, asked before every capture.
  Future<CameraMode> Function()? cameraModeFor;

  late final CameraLane _camera =
      CameraLane(log: (line) => _vcLog('[HOLLOW-VC] $line'));

  /// The saved blur choice, asked before every capture.
  Future<bool> Function()? cameraBlurFor;

  /// The running camera's blur; null while no camera runs.
  void Function(CameraBlurLive? live)? onCameraBlur;
  void Function(CameraBlurProblem problem)? onCameraBlurProblem;

  /// The person lets this room see them without blur, or they left it.
  void Function(bool waived)? onCameraBlurWaived;

  late final CameraBlur _blur = CameraBlur(
    onLive: (live) => onCameraBlur?.call(live),
    onProblem: (problem) => onCameraBlurProblem?.call(problem),
    onDead: (id) => unawaited(_withCamera(() async {
      // Another camera may have taken its place while this waited.
      final failure = _blur.failureOf(id);
      if (!_isCameraOn || failure == null) return;
      onCameraBlurProblem?.call(failure);
      await _stopCameraInner();
      onCameraLost?.call();
    }).catchError((Object e) =>
        _vcLog('[HOLLOW-VC] Turning off the camera without its blur: $e'))),
    onWaived: (waived) => onCameraBlurWaived?.call(waived),
    onReading: (reading) => _takeBlurAdvice(
        _camera.noteBlur(reading, viewers: _cameraLegs.length)),
    log: (line) => _vcLog('[HOLLOW-VC] $line'),
  );

  /// Peers whose leg carries our camera right now, and the rung each is held
  /// to. A leg still waiting to be offered it is no viewer yet.
  final Set<String> _cameraLegs = {};
  final Map<String, VideoRung> _cameraRungs = {};

  /// The running camera opened again (null while it is closed for that), so
  /// the self-view follows.
  void Function(MediaStream? stream)? onLocalCamera;

  /// The camera would not open again after a change and is off.
  void Function()? onCameraLost;

  final Map<String, RTCVideoRenderer> _remoteVideoRenderers = {};

  final Map<String, MediaStream> _remoteVideoStreams = {};

  /// Which remote video streams are synthetic (Dart-owned). Streams from
  /// onTrack belong to libwebrtc and must NOT be disposed from Dart; only
  /// ones we created via createLocalMediaStream are safe to dispose.
  final Map<String, bool> _remoteVideoStreamSynthetic = {};

  /// Callback when a remote peer's video track arrives or is removed.
  void Function(String peerId, RTCVideoRenderer? renderer)? onRemoteVideoChanged;

  /// Fired when a peer's audio connection reaches connected/stable, so the
  /// provider can send screen share offers.
  void Function(String peerId)? onPeerConnected;

  /// One hold-open watchdog per peer leg, created when that leg first
  /// connects. The mesh used to close a peer outright on `failed` with no
  /// recovery attempt, so a member whose Wi-Fi hiccuped dropped out of the
  /// channel. Per peer, not per channel: one member on hotel Wi-Fi is that
  /// member's problem and must not cost anyone else their audio or picture.
  final Map<String, LinkWatchdog> _linkWatch = {};

  /// Peers we are deliberately tearing down. `closePeer` calls `pc.close()`,
  /// which reports `closed` straight back into the state handler, where the
  /// watchdog would read it as the remote end going away.
  final Set<String> _closingPeers = {};

  /// When a rebuild of this peer's leg last began, on EITHER side.
  ///
  /// Both ends watch the same leg and both can decide it is broken seconds
  /// apart: without a window the second one tears down what the first just
  /// rebuilt, and neither dials again. Claimed when we rebuild, when we ask
  /// the peer to, and when we accept a rebuild offer of theirs.
  final Map<String, DateTime> _legRebuiltAt = {};

  /// How long one rebuild owns the recovery of a leg. Comfortably longer than
  /// a PC bring-up, which is what a rebuild is.
  @visibleForTesting
  static Duration legRebuildWindow = const Duration(seconds: 10);

  /// How long a gossip neighbour's leg may take to come up before we ask a
  /// forwarder for its voice and reach for the leg again.
  @visibleForTesting
  Duration legSetupGrace = const Duration(seconds: 10);

  /// Slow retries for legs whose whole hold-open window was spent.
  ///
  /// A DM call that gives up hangs up and can be redialed. A voice channel
  /// has no such moment: the member is still in the roster, so a leg
  /// abandoned here would be silent forever.
  final Map<String, Timer> _legRedial = {};

  /// Whether [peerId] is still in the voice channel we are in. Injected by the
  /// provider, which owns the participant sets; null means "assume yes".
  bool Function(String peerId)? isChannelParticipant;

  /// Deafen and per-peer volumes live on the RECEIVER, so a rebuilt leg
  /// arrives with a brand new receiver at full volume. Held here so
  /// [_restorePeerAudioState] can put them back.
  bool _isDeafened = false;
  bool get isDeafened => _isDeafened;
  final Map<String, double> _peerVolumes = {};

  /// Whether received voices play from the Windows share redirect.
  final _redirect = VoiceRedirectArm<(String, RTCRtpReceiver)>();

  /// Publish a peer leg's health for the UI.
  void Function(String peerId, LinkHealthSnapshot snapshot)? onLinkHealth;

  /// Publish a peer leg's route for the UI; null once the leg is gone.
  void Function(String peerId, MediaRoute? route)? onLinkRoute;

  /// Publish a peer leg's network delay for the UI; null once the leg is gone.
  void Function(String peerId, NetworkDelay? delay)? onLinkDelay;

  /// A leg spent its whole hold-open window without connecting.
  void Function(String peerId)? onLegGiveUp;

  /// Whether our relay link can carry a renegotiation offer right now,
  /// injected so the service never reaches into Riverpod.
  bool Function()? canSignal;

  /// How long a `failed` before this link's first connect is held, waiting
  /// for a late candidate, before it counts as a setup failure.
  @visibleForTesting
  Duration setupFailureGrace = kSetupFailureGrace;

  /// Legs that failed before their first connect, held for the grace.
  final Map<String, ({RTCPeerConnection pc, SetupFailureGrace grace})>
      _setupFailure = {};

  /// Peers that need camera renegotiation once their PC reaches stable state.
  final Set<String> _pendingCameraReneg = {};

  /// Peers whose re-captured mic still waits for its offer: the leg was not
  /// stable when the swap or heal ran.
  final Set<String> _pendingMicReneg = {};

  /// Per connection: the mic sections re-captures retired and stopped.
  final Expando<RetiredSections> _retiredSections = Expando('micSections');
  RetiredSections _sectionBook(RTCPeerConnection pc) =>
      _retiredSections[pc] ??= RetiredSections();

  /// Per connection: remote descriptions being applied, during which no
  /// retired section is judged.
  final Expando<int> _applyingRemote = Expando('applyingRemote');

  /// Leg rebuilds a peer can cause (an over-cap description, HOL-SEC-274; a
  /// voice lost to a section we stopped; a mic heal over its budget), spaced
  /// so a hostile peer gets one per growing interval, never a loop.
  final RebuildBackoff _forcedRebuilds = RebuildBackoff();
  final RebuildBackoff _micHeals = RebuildBackoff(first: const Duration(seconds: 5));
  final Map<String, Timer> _forcedRebuildRetry = {};

  /// Per leg: whether the peer's latest description names [kCameraSframeMark],
  /// i.e. it moves its own camera cryptors as we move ours.
  final Map<String, bool> _camMarks = {};

  /// Legs rebuilt because a camera cryptor moved toward a peer that does not
  /// move its own (HOL-SEC-276); until then its camera decryptor's failures
  /// are this leg's, not the group key's.
  final Set<String> _camRebuildDue = {};

  /// The one timer per leg a camera rebuild waits on (the beat, then its
  /// spacing); only a fresh leg ends it, a peer offer never does.
  final Map<String, Timer> _camRebuildBeat = {};
  RebuildBackoff _cameraRebuilds = RebuildBackoff(
      first: const Duration(seconds: 10), max: const Duration(minutes: 1));

  /// The first camera rebuild spacing, doubling to six times it.
  @visibleForTesting
  set cameraRebuildSpacing(Duration first) =>
      _cameraRebuilds = RebuildBackoff(first: first, max: first * 6);

  /// How long a camera rebuild waits for the negotiation in hand to finish.
  @visibleForTesting
  Duration cameraRebuildBeat = const Duration(milliseconds: 800);

  /// A peer offer still sent on a section we had stopped (both re-captured
  /// within a round trip): unless the peer offers again (its own heal, which a
  /// 0.14.x peer lacks), the leg is rebuilt when this fires.
  final Map<String, Timer> _peerVoiceWatch = {};
  @visibleForTesting
  static Duration peerVoiceHealWait = const Duration(seconds: 4);

  /// Bumped by [closeAll]: a re-capture that outlives its session sees it.
  int _sessionGen = 0;

  /// Per connection: re-offers begun, so a native step that answers late
  /// knows whether a newer one has taken over.
  final Expando<int> _offerSeq = Expando('offerSeq');

  /// Set once a re-offer of ours left on that connection: a `reneg_answer` for
  /// a leg since rebuilt must not land on the fresh one's initial offer.
  final Expando<bool> _renegOut = Expando('renegOut');

  /// Re-captures queued, and the newest that began: one that answers after
  /// the lock bound freed the lock must not undo a newer one.
  int _micSwapsQueued = 0;
  int _micSwapRunning = 0;

  bool get isCameraOn => _isCameraOn;

  /// The rungs our camera is sent on, for the viewers it has.
  List<VideoRung> get cameraLadderNow =>
      _camera.ladder(viewers: _cameraLegs.length);

  @visibleForTesting
  VideoRung? debugCameraRung(String peerId) => _cameraRungs[peerId];

  @visibleForTesting
  void debugHoldCamera(String peerId, VideoRung rung) =>
      _cameraRungs[peerId] = rung;

  @visibleForTesting
  Future<void> debugCameraReading(String peerId, CameraReading reading) =>
      _noteCameraReading(peerId, reading);

  /// Local camera stream (for local renderer in provider).
  MediaStream? get localVideoStream => _localVideoStream;

  VoiceChannelService({
    required this.localPeerId,
    required this.iceServers,
    @visibleForTesting AloneMeterKeeper<MediaStream, Object>? aloneMeter,
  }) : _aloneMeter = aloneMeter ?? _newAloneMeter();

  bool get isActive => _serverId != null;

  /// A native re-offer step that does not answer within this has failed.
  @visibleForTesting
  static Duration nativeStepBound = const Duration(seconds: 10);

  /// Builds every leg's connection; tests hand in a fake.
  @visibleForTesting
  Future<RTCPeerConnection> Function(Map<String, dynamic> config) pcFactory =
      createPeerConnection;

  int get peerCount => _peerConnections.length;

  /// Set of peer IDs we currently have audio PCs with.
  Set<String> get connectedPeerIds => _peerConnections.keys.toSet();

  /// The live audio-mesh PC to [peerId], if any. Read-only: `watchScreenShare`
  /// probes it for the viewer's route hint, and must never store or close
  /// through this.
  RTCPeerConnection? pcFor(String peerId) => _peerConnections[peerId];

  /// Seat [pc] as the leg to [peerId], its transport states routed as a dialed
  /// leg's are.
  @visibleForTesting
  void debugAdoptPeer(String peerId, RTCPeerConnection pc) {
    _peerConnections[peerId] = pc;
    pc.onConnectionState = (state) => _onPeerConnectionState(peerId, pc, state);
  }

  // Lifecycle

  Future<void> startAudio(String serverId, String channelId) async {
    final gen = _sessionGen;
    _serverId = serverId;
    _channelId = channelId;
    _aloneMeterOff = false;
    // Keeps a pending completer: a leg built before this call already waits
    // on it (the peer's offer can beat our own join here).
    final micSettled = _localAudioSettled.isCompleted
        ? (_localAudioSettled = Completer<void>())
        : _localAudioSettled;

    final cryptor =
        frameCryptor = FrameCryptorService(factory: debugCryptorFactory);
    await cryptor.init(sharedKey: true);
    if (gen != _sessionGen) {
      await cryptor.dispose();
      return;
    }
    cryptor.onCryptorStateChanged = (participantId, kind, isReceiver, state) {
      // Screen-share cryptors use participant 'screen:$peerId' - collapse to
      // the mesh peer so the heal ladder tracks one entry per peer. Our ingest
      // to a forwarder ([ingestCryptorName]) yields '<forwarder>/<n>', which is
      // no mesh peer; the ladder ignores its sender side anyway.
      final peerId = participantId.startsWith('screen:')
          ? participantId.substring('screen:'.length)
          : participantId.startsWith('ingest:')
              ? participantId.substring('ingest:'.length)
              : participantId;
      // Black until the fresh leg: no group key is at fault.
      if (kind == 'video' &&
          isReceiver &&
          !participantId.startsWith('screen:') &&
          _camRebuildDue.contains(peerId) &&
          FrameCryptorService.isFailureState(state)) {
        return;
      }
      onSframeCryptorState?.call(peerId, kind, isReceiver, state);
    };

    // Send the chain's settings and decide the WebRTC-NS fallback BEFORE
    // building constraints (see the matching note in voice_service.dart).
    await _syncVoiceChain();
    if (gen != _sessionGen) return;
    final audioConstraints = <String, dynamic>{
      'echoCancellation': true,
      // WebRTC NS off while the chain suppresses (unless fallback re-armed).
      'noiseSuppression': _wantWebrtcNs,
      'googNoiseSuppression': _wantWebrtcNs,
      // AGC OFF, see the matching note in voice_service.dart: WebRTC's AGC
      // fought the voice chain's leveler with a conservative -18 dBFS
      // target, leaving the mic quiet. The chain owns loudness; AEC stays
      // on. project_voice_agc_loudness_rvox.
      'autoGainControl': false,
      'googAutoGainControl': false,
    };
    if (preferredAudioInputDeviceId != null) {
      audioConstraints['optional'] = [
        {'sourceId': preferredAudioInputDeviceId}
      ];
      _vcLog('[HOLLOW-VC] Requesting input device: $preferredAudioInputDeviceId');
    }

    // Listening for the overlay gives the mic back before the call opens it.
    // Legs built meanwhile already wait on [micSettled], which completes only
    // once our own getUserMedia below has settled; a failed handover must
    // not leave it pending.
    try {
      await overlayMic.yieldToCall(OverlayMicHold.voiceChannel);
    } catch (e) {
      _vcLog('[HOLLOW-VC] Overlay listening handover failed: $e');
    }
    if (gen != _sessionGen) return;

    try {
      final stream = await _capture(gen, {
        'audio': audioConstraints,
        'video': false,
      });
      if (stream == null) return;
      _localAudioStream = stream;
      _capturedAudioInputDeviceId = preferredAudioInputDeviceId;
      final tracks = stream.getAudioTracks();
      _vcLog('[HOLLOW-VC] Got local audio, tracks=${tracks.length}');
      // A join muted before the mic opened starts with its track off.
      if (_isMuted) {
        for (final track in tracks) {
          track.enabled = false;
        }
      }

      // The input threshold rides the same process-global processor; NOT
      // setVolume(), which only scales remote tracks.
      try {
        await InputGate.reapply();
      } catch (e) {
        _vcLog('[HOLLOW-VC] Failed to apply the input threshold: $e');
      }

      // Do NOT bypass Apple's Voice-Processing IO: it kills Apple's hardware
      // AEC, giving echo everywhere and a persistent feedback howl on the
      // loudspeaker route. See voice_service._captureLocalAudio.
    } catch (e) {
      _vcLog('[HOLLOW-VC] Failed to capture audio: $e');
      // Proceed without audio — user can still hear others.
    }
    if (gen != _sessionGen) return;
    if (!micSettled.isCompleted) micSettled.complete();

    if (preferredAudioOutputDeviceId != null) {
      try {
        await Helper.selectAudioOutput(preferredAudioOutputDeviceId!);
      } catch (_) {}
      if (gen != _sessionGen) return;
    }

    _startVadTimer();
    unawaited(_reconcileAloneMeter());
  }

  /// getUserMedia for session [gen]. A native prompt can outlast its room, and
  /// nothing else knows of a capture that lands after [closeAll]: it is freed
  /// here, and the answer is null.
  Future<MediaStream?> _capture(
      int gen, Map<String, dynamic> constraints) async {
    final stream = await navigator.mediaDevices.getUserMedia(constraints);
    if (gen == _sessionGen) return stream;
    _vcLog('[HOLLOW-VC] Freeing a capture whose room was left meanwhile');
    await _freeCapture(stream);
    return null;
  }

  /// Completes once [startAudio] holds its microphone or gave up on it.
  Completer<void> _localAudioSettled = Completer<void>();

  /// A leg built before the microphone is open carries no sender, so our
  /// voice never reaches that peer and our capture never runs (a joiner's
  /// answer can beat its own getUserMedia). Waits AFTER the leg exists, so
  /// its early ICE candidates queue on it.
  /// Bounded: a capture stuck behind an OS prompt must not hold the leg.
  Future<bool> _awaitLocalAudio(String peerId, RTCPeerConnection pc) async {
    final settled = _localAudioSettled;
    if (!settled.isCompleted) {
      await settled.future
          .timeout(const Duration(seconds: 5), onTimeout: () {});
    }
    return identical(_peerConnections[peerId], pc);
  }

  /// Initiate WebRTC connection to a peer who is already in the channel.
  /// Only call this if localPeerId < peerId (glare prevention).
  Future<void> connectToPeer(String peerId) async {
    if (_serverId == null || _channelId == null) return;

    _vcLog('[HOLLOW-VC] Creating offer for peer $peerId');
    final pc = await _createPeerConnection(peerId);
    if (pc == null) return;
    try {
      if (!await _awaitLocalAudio(peerId, pc)) return;
      await _addLocalAudioTracks(peerId, pc);

      final offer = await pc.createOffer();
      final mungedSdp = _mungeOpusParams(offer.sdp!);
      await _describe(
          peerId, pc, RTCSessionDescription(mungedSdp, offer.type));

      final payload = jsonEncode({'sdp': _forPeer(peerId, mungedSdp)});
      await network_api.voiceChannelSendSignal(
        serverId: _serverId!,
        channelId: _channelId!,
        peerId: peerId,
        signalType: 'sdp_offer',
        payload: payload,
      );
    } catch (e) {
      // A throw here leaves a live PC (already in _peerConnections)
      // stranded; dispose it so its libwebrtc thread-set cannot leak.
      _vcLog('[HOLLOW-VC] connectToPeer($peerId) failed, closing PC: $e');
      await closePeer(peerId);
      rethrow;
    }
  }

  // Signal handling

  Future<void> handleSignal(
    String peerId,
    String signalType,
    String payload,
    String serverId,
    String channelId,
  ) async {
    switch (signalType) {
      case 'sdp_offer':
        await _handleSdpOffer(peerId, payload, serverId, channelId);
      case 'sdp_answer':
        await _handleSdpAnswer(peerId, payload);
      case 'ice':
        await _handleIce(peerId, payload);
      case 'reneg_offer':
        await _handleRenegOffer(peerId, payload, serverId, channelId);
      case 'reneg_answer':
        await _handleRenegAnswer(peerId, payload);
      case 'leg_restart':
        await _handleLegRestart(peerId);
      case 'sdp_over_cap':
        _onSdpOverCap(peerId, _overCapOf(payload));
      case 'fwd_want':
        _onForwardWant(peerId, payload);
    }
  }

  Future<void> _handleSdpOffer(
    String peerId,
    String payload,
    String serverId,
    String channelId,
  ) async {
    final v = jsonDecode(payload);
    final sdp = v['sdp'] as String? ?? '';
    if (sdp.isEmpty) return;
    // Before the leg is replaced: a refused offer leaves the old one standing.
    if (sdpOverSectionCap(sdp)) {
      _onSdpOverCap(peerId, 'sdp_offer');
      return;
    }

    if (!_peerConnections.containsKey(peerId) && _peerConnections.length >= maxVoicePcs) {
      _vcLog('[HOLLOW-VC] Rejecting SDP offer from $peerId — voice PC cap ($maxVoicePcs) reached');
      return;
    }

    // A fresh initial offer for a leg we already hold IS the peer's rebuild.
    // Claim the window so our own watchdog does not decide, a second later,
    // to tear down the connection they have just rebuilt.
    if (_peerConnections.containsKey(peerId)) {
      _legRebuiltAt[peerId] = DateTime.now();
    }

    _vcLog('[HOLLOW-VC] Received SDP offer from $peerId');
    final pc = await _createPeerConnection(peerId);
    if (pc == null) return;
    try {
      if (!await _awaitLocalAudio(peerId, pc)) return;
      await _addLocalAudioTracks(peerId, pc);

      _noteRemoteSdp(peerId, sdp);
      await _audioGuard(peerId, pc)
          .setRemote(RTCSessionDescription(sdp, 'offer'));
      _remoteDescSet[peerId] = true;
      // A fresh leg: nothing a forced rebuild waited for is left to fix.
      _forcedRebuildRetry.remove(peerId)?.cancel();
      await _flushPendingCandidates(peerId, pc, sdp);

      final answer = await pc.createAnswer();
      final mungedSdp = _mungeOpusParams(answer.sdp!);
      await _describe(
          peerId, pc, RTCSessionDescription(mungedSdp, answer.type));

      final answerPayload = jsonEncode({'sdp': _forPeer(peerId, mungedSdp)});
      await network_api.voiceChannelSendSignal(
        serverId: serverId,
        channelId: channelId,
        peerId: peerId,
        signalType: 'sdp_answer',
        payload: answerPayload,
      );

      // With the camera on, renegotiate to add the video track now that the
      // initial audio connection is established.
      await _offerWhatWaits(peerId, pc);
    } catch (e) {
      // setRemoteDescription on an unsupported-codec SDP is a classic throw
      // point; dispose the stranded PC before propagating.
      _vcLog('[HOLLOW-VC] _handleSdpOffer($peerId) failed, closing PC: $e');
      // A newer offer may have replaced this leg while it was described.
      if (identical(_peerConnections[peerId], pc)) await closePeer(peerId);
      rethrow;
    }
  }

  Future<void> _handleSdpAnswer(String peerId, String payload) async {
    final pc = _peerConnections[peerId];
    if (pc == null) return;

    final v = jsonDecode(payload);
    final sdp = v['sdp'] as String? ?? '';
    if (sdp.isEmpty) return;

    // A stable PC has no pending local offer, and applying an answer would
    // throw "Called in wrong state: stable" for a duplicate or late one.
    // Skip it rather than surface a platform error through the zone handler.
    if (pc.signalingState == RTCSignalingState.RTCSignalingStateStable) {
      _vcLog('[HOLLOW-VC] Ignoring SDP answer from $peerId — PC already stable');
      return;
    }
    if (sdpOverSectionCap(sdp)) {
      _onSdpOverCap(peerId, 'sdp_answer');
      return;
    }

    _vcLog('[HOLLOW-VC] Received SDP answer from $peerId');
    _noteRemoteSdp(peerId, sdp);
    await _applyRemote(peerId, pc, sdp, 'answer');
    _remoteDescSet[peerId] = true;
    // A fresh leg: nothing a forced rebuild waited for is left to fix.
    _forcedRebuildRetry.remove(peerId)?.cancel();
    await _flushPendingCandidates(peerId, pc, sdp);
    _scheduleMicHeal(peerId, pc);

    // With the camera on, renegotiate to add the video track now that the
    // initial audio connection is established.
    await _offerWhatWaits(peerId, pc);
  }

  /// The camera, and a microphone that changed senders during the leg's first
  /// negotiation, in one offer.
  Future<void> _offerWhatWaits(String peerId, RTCPeerConnection pc) async {
    if (await _bringCamera(peerId, pc)) {
      _pendingMicReneg.remove(peerId);
    } else if (identical(_peerConnections[peerId], pc) &&
        _pendingMicReneg.remove(peerId)) {
      await _sendRenegotiationOffer(peerId);
    }
  }

  Future<void> _handleIce(String peerId, String payload) async {
    final v = jsonDecode(payload);
    final candidate = v['candidate'] as String? ?? '';
    final sdpMid = v['sdpMid'] as String?;
    final sdpMLineIndex = (v['sdpMLineIndex'] as num?)?.toInt();
    if (candidate.isEmpty) return;

    final ice = RTCIceCandidate(candidate, sdpMid, sdpMLineIndex);

    if (_remoteDescSet[peerId] != true ||
        _peerConnections[peerId] == null) {
      // Cap pending ICE candidates per peer.
      final pending = _pendingCandidates.putIfAbsent(peerId, () => []);
      if (pending.length >= 100) {
        _vcLog('[HOLLOW-SECURITY] ICE candidate limit (100) reached for $peerId — dropping');
        return;
      }
      pending.add(ice);
      return;
    }
    try {
      await _peerConnections[peerId]!.addCandidate(ice);
    } catch (e) {
      _vcLog('[HOLLOW-VC] addCandidate failed for $peerId: $e');
    }
  }

  // Peer management

  /// Called when a remote peer joins our voice channel.
  /// Determines who should create the offer (glare prevention).
  Future<void> onPeerJoinedMyChannel(String peerId) async {
    // BELT: never dial ourselves. A self id reaching here is an upstream
    // participant-set bug, and the dial can only mint dead PCs and "No
    // session" storms.
    if (peerId == localPeerId) {
      _vcLog('[HOLLOW-VC] Ignoring self id in participant dial: $peerId');
      return;
    }
    _scheduleWants();
    // In gossip mode, only connect to gossip neighbors.
    if (gossipMode && !gossipNeighbors.contains(peerId)) {
      return; // Not a gossip neighbor — skip (audio forwarded via neighbors).
    }
    // Already connected or mid-connect: the join announcement arrives twice
    // by design (MLS broadcast plus plaintext fan; see _connecting).
    if (_peerConnections.containsKey(peerId)) return;
    if (_connecting.contains(peerId)) return;
    if (_peerConnections.length >= maxVoicePcs) {
      _vcLog('[HOLLOW-VC] Voice PC cap reached ($maxVoicePcs), skipping $peerId');
      return;
    }

    // Glare prevention: lower peer_id creates the offer.
    if (localPeerId.compareTo(peerId) < 0) {
      await _dial(peerId);
    }
    // Otherwise, wait for the other peer to send us an offer.
  }

  /// Offers [peerId] a leg, and another when they left and were back before
  /// this one was made: their return found it still under way.
  Future<void> _dial(String peerId) async {
    final gen = _sessionGen, left = _departures[peerId];
    _connecting.add(peerId);
    try {
      await connectToPeer(peerId);
    } catch (_) {
      if (gen == _sessionGen && left == _departures[peerId]) rethrow;
    } finally {
      if (gen == _sessionGen) _connecting.remove(peerId);
    }
    if (gen == _sessionGen &&
        left != _departures[peerId] &&
        (isChannelParticipant?.call(peerId) ?? false)) {
      await onPeerJoinedMyChannel(peerId);
    }
  }

  /// Called when a remote peer leaves the voice channel.
  Future<void> onPeerLeftMyChannel(String peerId) async {
    _departures[peerId] = (_departures[peerId] ?? 0) + 1;
    _micTries.remove(peerId)?.stop();
    await closePeer(peerId);
  }

  /// How often each peer left this session, so a leg still being built when
  /// they went is dropped: [closePeer] finds nothing of it to close.
  final Map<String, int> _departures = {};

  Future<void> closePeer(String peerId) async {
    _closingPeers.add(peerId);
    // Before the first await: what arrives from here on is for the next leg.
    _pendingCandidates.remove(peerId);
    _remoteDescSet.remove(peerId);
    _setupFailure.remove(peerId)?.grace.cancel();
    _micTries[peerId]
      ?..pause()
      ..marked = false;
    final keptMic = _keptMics.remove(peerId);
    _linkWatch.remove(peerId)?.stop();
    _cameraOffLeg(peerId);
    // Whatever was last said about this leg is moot now, and a leg torn down
    // AFTER its watchdog was already gone has nothing left to retract it.
    // Callers that mean to keep a flair up republish it straight after.
    onLinkHealth?.call(peerId, const LinkHealthSnapshot());
    onLinkRoute?.call(peerId, null);
    onLinkDelay?.call(peerId, null);
    final pc = _peerConnections.remove(peerId);
    if (pc != null) {
      unawaited(_reconcileAloneMeter());
      _vcLog('[HOLLOW-VC] Closing connection to $peerId');
      _audioGuards[pc]?.close();
      await pc.close();
      await pc.dispose();
    }
    await _freeKeptMic(keptMic);
    _closingPeers.remove(peerId);
    _pendingCameraReneg.remove(peerId);
    _cameraAwaitsKey.remove(peerId);
    _pendingMicReneg.remove(peerId);
    _camMarks.remove(peerId);
    _camRebuildDue.remove(peerId);
    _camRebuildBeat.remove(peerId)?.cancel();
    _peerVoiceWatch.remove(peerId)?.cancel();

    final renderer = _remoteVideoRenderers.remove(peerId);
    if (renderer != null) {
      renderer.srcObject = null;
      await renderer.dispose();
      onRemoteVideoChanged?.call(peerId, null);
    }
    final removedStream = _remoteVideoStreams.remove(peerId);
    final wasSynthetic = _remoteVideoStreamSynthetic.remove(peerId) ?? false;
    if (removedStream != null && wasSynthetic) {
      try {
        await removedStream.dispose();
      } catch (e) {
        _vcLog('[HOLLOW-VC] Stream dispose failed for $peerId (non-fatal): $e');
      }
    }

    _prevEnergy.remove('in-$peerId');
    _fwdOut.remove(peerId);
    _fwdIn.remove(peerId);
    _fwdSilent.remove(peerId);
    _fwdWanted.remove(peerId);
    _wantSent.remove(peerId);
    _fwdReneg.cancel(peerId);
    // A close can outlast the peer's return: by then the name is the next
    // leg's, which found the old cryptors gone and made its own.
    if (_peerConnections[peerId] == null) {
      // Bounded: behind a native step that never answers, the next leg would
      // never be built. It still runs before that leg's own cryptors.
      await frameCryptor
          ?.disableForPeer(peerId)
          .timeout(nativeStepBound, onTimeout: () {});
    }
    _gossipSources.remove(peerId);
    await _forwardGossipSources();
    _scheduleWants();
  }

  /// Per leg, what follows a microphone that could not be sealed on it. Kept
  /// across a rebuild of the leg, gone once sealed or with the member.
  final Map<String, MicSealTries> _micTries = {};

  /// Our microphone could be sealed toward nobody here and stays off until the
  /// person unmutes ([setMuted] tries again) or a leg is rebuilt.
  void Function()? onMicUnsealed;

  MicSealTries _triesFor(String peerId) => _micTries[peerId] ??= MicSealTries(
      again: () => unawaited(_sendMicAgain(peerId).catchError((Object e) =>
          _vcLog('[HOLLOW-VC] $peerId: sending the mic again failed: $e'))),
      rebuild: () => _forcedRebuild(peerId),
      onGiveUp: () {
        _vcLog('[HOLLOW-SECURITY] $peerId: the mic could not be sealed; it '
            'stays off this leg');
        if (_heardBySomeone) {
          _showHealth(peerId, const LinkHealthSnapshot());
        } else {
          onMicUnsealed?.call();
        }
      });

  bool get _heardBySomeone => _peerConnections.keys.any(
      (p) => frameCryptor?.sealedKinds(p).contains('audio') ?? false);

  /// Publishes [snapshot] for [peerId]'s tile. A member our microphone was
  /// given up on is not a healthy one, whatever the transport says.
  void _showHealth(String peerId, LinkHealthSnapshot snapshot) {
    final tries = _micTries[peerId];
    final unheard =
        snapshot.health == LinkHealth.healthy && (tries?.gaveUp ?? false);
    tries?.marked = unheard;
    onLinkHealth?.call(peerId,
        unheard ? const LinkHealthSnapshot(health: LinkHealth.lost) : snapshot);
  }

  /// Runs [body] once every earlier change of a leg's microphone is done.
  Future<T> _withMic<T>(String what, Future<T> Function() body) {
    final run = _micSwapLock.then((_) => body());
    _micSwapLock = _releasedAfter(run, what);
    return run;
  }

  /// Puts the microphone on a sender of its own on [peerId]'s leg, sealed
  /// before a description of ours may let it out; before the key its cryptor
  /// drops every frame. False when it could not be sealed (off this leg again,
  /// the others untouched, and [_micTries] goes on) or [superseded] took over.
  ///
  /// EVERY microphone sender of a room is made here. The track is shared by all
  /// legs, so nothing here may disable it.
  Future<bool> _sendMicTo(String peerId, RTCPeerConnection pc,
          MediaStreamTrack track, MediaStream stream,
          {bool Function()? superseded}) =>
      _whileSealing(pc, () async {
        final sender = await pc.addTrack(track, stream);
        if (superseded?.call() ?? false) {
          // The newer swap may have read this leg before our sender landed.
          await pc.removeTrack(sender);
          return false;
        }
        return _sealMicTo(peerId, pc, sender, fresh: true);
      });

  /// Seals [sender], which carries the microphone, or takes it off [pc].
  Future<bool> _sealMicTo(
      String peerId, RTCPeerConnection pc, RTCRtpSender sender,
      {bool fresh = false}) async {
    bool live() => identical(_peerConnections[peerId], pc);
    // A leg on its way out must not take the next one's cryptor.
    if (!live()) return false;
    _triesFor(peerId).sealing();
    var bind = SframeBind.failed;
    try {
      bind = await frameCryptor?.rebindSender(peerId, sender,
              kind: 'audio', fresh: fresh, beforeKey: true) ??
          SframeBind.failed;
    } catch (e) {
      _vcLog('[HOLLOW-VC] $peerId: SFrame mic sender bind failed: $e');
    }
    if (!live()) return false;
    if (bind != SframeBind.failed) {
      final tries = _micTries.remove(peerId)?..stop();
      if (tries?.marked ?? false) {
        _showHealth(peerId, const LinkHealthSnapshot());
      }
      // Someone hears us: an unmute reads as unmuted now, so whoever was given
      // up on while nobody did needs a mark of their own.
      for (final MapEntry(key: other, value: t) in _micTries.entries.toList()) {
        if (t.gaveUp && !t.marked) {
          _showHealth(other, const LinkHealthSnapshot());
        }
      }
      return true;
    }
    _vcLog('[HOLLOW-SECURITY] $peerId: the mic could not be sealed; taking it '
        'off this leg');
    await _takeMicOff(peerId, pc, sender);
    return false;
  }

  /// Takes a microphone that must not go on off [peerId]'s leg, and tries again
  /// there.
  Future<void> _takeMicOff(
      String peerId, RTCPeerConnection pc, RTCRtpSender sender) async {
    bool live() => identical(_peerConnections[peerId], pc);
    var off = false;
    try {
      _sectionBook(pc).retired.add(sender.senderId);
      off = await pc.removeTrack(sender);
    } catch (e) {
      _vcLog('[HOLLOW-VC] $peerId: removing the unsealed mic failed: $e');
    }
    if (!live()) return;
    if (off) {
      _triesFor(peerId).failed();
      // The next try can get this very sender back, one that never sent.
      await frameCryptor?.disableSender(peerId);
      return;
    }
    // No other way to silence this member alone.
    _vcLog('[HOLLOW-SECURITY] $peerId: the mic does not come off, closing the '
        'leg and building another');
    await closePeer(peerId);
    final tries = _triesFor(peerId)..failed();
    // No leg is left to try a fresh sender on.
    tries.pause();
    if (!tries.gaveUp) _forcedRebuild(peerId);
  }

  /// The sender carrying our own microphone on [peerId]'s leg now.
  Future<RTCRtpSender?> _micSenderTo(
          String peerId, RTCPeerConnection pc) async =>
      (await pc.getSenders())
          .where((s) => s.track?.kind == 'audio' && !_isFwdSender(peerId, s))
          .firstOrNull;

  Future<void> _sendMicAgain(String peerId) => _withMic('retry', () async {
        final pc = _peerConnections[peerId];
        final stream = _localAudioStream;
        final track = stream?.getAudioTracks().firstOrNull;
        // Whatever held the lock before may have sealed one.
        if (pc == null || track == null) return;
        if (!(_micTries[peerId]?.off ?? false)) return;
        try {
          // One is there when a step before landed and its answer did not.
          final there = await _micSenderTo(peerId, pc);
          if (there == null || there.track?.id == track.id) {
            await _freeKeptMic(_keptMics.remove(peerId));
          }
          final sealed = there == null
              ? await _sendMicTo(peerId, pc, track, stream!)
              : await _whileSealing(pc, () => _sealMicTo(peerId, pc, there));
          if (sealed) await _offerMic(peerId, pc);
        } catch (e) {
          _vcLog('[HOLLOW-VC] $peerId: sending the mic again failed: $e');
          if (identical(_peerConnections[peerId], pc)) {
            _triesFor(peerId).failed();
          }
        }
      });

  /// Microphones a switch replaced that a leg would not let go of. That member
  /// still hears the old one, so it follows the mute and lives as long as its
  /// leg does.
  final Map<String, MediaStream> _keptMics = {};

  /// Microphones a switch under way replaces: the legs it has not come to yet
  /// still carry them, so they follow the mute too.
  final Set<MediaStream> _leavingMics = {};

  /// A native step of [peerId]'s microphone switch threw or said no. A leg that
  /// still carries the [old] one keeps it alive; one left without either is as
  /// badly off as after a failed seal.
  Future<void> _afterFailedSwap(String peerId, RTCPeerConnection pc,
      MediaStreamTrack newTrack, MediaStream old) async {
    RTCRtpSender? on;
    var known = true;
    try {
      on = await _micSenderTo(peerId, pc);
    } catch (_) {
      known = false;
    }
    if (!identical(_peerConnections[peerId], pc)) return;
    final carriesOld = on != null && on.track?.id != newTrack.id;
    if (carriesOld || !known) _keptMics.putIfAbsent(peerId, () => old);
    if (!carriesOld) _triesFor(peerId).failed();
  }

  /// [stream] is off one leg; the last one it was kept for stops it.
  Future<void> _freeKeptMic(MediaStream? stream) async {
    if (stream != null && !_keptMics.containsValue(stream)) {
      await _disposeReplacedMicStream(stream);
    }
  }

  /// Offers a microphone that changed senders, now or once the leg settles.
  Future<void> _offerMic(String peerId, RTCPeerConnection pc) async {
    if (_settled(peerId, pc)) {
      await _sendRenegotiationOffer(peerId);
    } else {
      _pendingMicReneg.add(peerId);
    }
  }

  /// (Re)binds the SFrame receiver cryptor to the CURRENT inbound audio
  /// receiver for [peerId]. enableForReceiver is idempotent per (peer, kind),
  /// so the old cryptor is dropped first; required after the remote side
  /// swaps its mic mid-call. Skipped before the key lands, where the
  /// key-apply path binds receivers itself.
  Future<void> _rebindSframeReceiver(
      String peerId, RTCPeerConnection pc, RTCRtpReceiver? receiver) async {
    if (frameCryptor == null || !frameCryptor!.isEnabled) return;
    try {
      final target = receiver ?? await _voiceToOpen(peerId, pc);
      if (target == null) return;
      await frameCryptor!
          .rebindReceiver(peerId, target, kind: 'audio', fresh: true);
      await frameCryptor!
          .setKeyIndexForPeer(peerId, frameCryptor!.currentKeyIndex);
      _vcLog('[HOLLOW-VC] SFrame receiver re-bound for $peerId');
    } catch (e) {
      _vcLog('[HOLLOW-VC] SFrame receiver rebind failed for $peerId: $e');
    }
  }

  /// [peerId]'s own voice among the leg's receivers, never one it forwards.
  Future<RTCRtpReceiver?> _voiceToOpen(String peerId, RTCPeerConnection pc) =>
      _audioGuard(peerId, pc).voiceToOpen(frameCryptor?.boundReceiver(peerId),
          skip: (r) => _isFwdReceiver(peerId, r));

  /// Enable SFrame receiver decryption on incoming audio tracks from a peer.
  Future<void> _enableSframeReceiver(String peerId, RTCPeerConnection pc) async {
    if (frameCryptor == null || !frameCryptor!.isEnabled) return;
    try {
      final target = await _voiceToOpen(peerId, pc);
      if (target != null) {
        await frameCryptor!.enableForReceiver(peerId, target);
      }
      await frameCryptor!.setKeyIndexForPeer(peerId, frameCryptor!.currentKeyIndex);
    } catch (e) {
      _vcLog('[HOLLOW-VC] Failed to enable SFrame receiver: $e');
    }
  }

  /// Puts the camera cryptor for [peerId] on the leg's CURRENT video sender:
  /// every camera enable, device switch and heal adds a new one, and a cryptor
  /// left on the old sender sends the new one in clear (HOL-SEC-276). [fresh]:
  /// the caller just added it, whose id can repeat the replaced sender's. False
  /// when no cryptor sits on it: the camera must not be offered, and is off
  /// this leg unless there is no key at all.
  Future<bool> _enableSframeSenderVideo(String peerId, RTCPeerConnection pc,
      {bool fresh = false}) async {
    final fc = frameCryptor;
    if (fc == null || !fc.isEnabled) return false;
    SframeBind bind;
    try {
      RTCRtpSender? live;
      for (final sender in await pc.getSenders()) {
        if (sender.track?.kind == 'video') live = sender;
      }
      if (live == null) return true;
      bind = await fc.rebindSender(peerId, live, kind: 'video', fresh: fresh);
    } catch (e) {
      _vcLog('[HOLLOW-VC] Failed to enable SFrame video sender: $e');
      bind = SframeBind.failed;
    }
    if (bind == SframeBind.moved) _cameraCryptorMoved(peerId, pc);
    if (bind != SframeBind.failed) return true;
    await _dropUnsealedCamera(peerId, pc);
    return false;
  }

  /// Takes our camera off [pc]: its sender has no cryptor although a key exists.
  Future<void> _dropUnsealedCamera(String peerId, RTCPeerConnection pc) async {
    _vcLog('[HOLLOW-SECURITY] $peerId: the camera could not be sealed; '
        'taking it off the leg and turning it off');
    try {
      for (final sender in await pc.getSenders()) {
        if (sender.track?.kind != 'video') continue;
        _sectionBook(pc).retired.add(sender.senderId);
        await pc.removeTrack(sender);
      }
    } catch (e) {
      _vcLog('[HOLLOW-VC] $peerId: taking the unsealed camera off failed: $e');
      // Whatever it still sends is black; the camera goes off everywhere.
      _localVideoStream?.getVideoTracks().firstOrNull?.enabled = false;
    }
    _cameraOffLeg(peerId);
    onCameraUnsealed?.call();
  }

  /// Puts the camera decryptor for [peerId] on [receiver], else on the video
  /// receiver the last negotiation settled as receiving (the peer's camera
  /// comes back on a new section after an off/on or a device switch).
  Future<void> _enableSframeReceiverVideo(String peerId, RTCPeerConnection pc,
      {RTCRtpReceiver? receiver}) async {
    final fc = frameCryptor;
    if (fc == null || !fc.isEnabled) return;
    try {
      final target = receiver ?? await videoReceiverInUse(pc);
      if (target == null) return;
      if (await fc.rebindReceiver(peerId, target, kind: 'video') ==
          SframeBind.moved) {
        _cameraCryptorMoved(peerId, pc);
      }
    } catch (e) {
      _vcLog('[HOLLOW-VC] Failed to enable SFrame video receiver: $e');
    }
  }

  /// A camera cryptor of ours left another sender or receiver of [peerId]'s
  /// leg. A peer that does not name [kCameraSframeMark] (0.14.x) keeps its own
  /// on the old section for good, so only a fresh leg lets it see us, and us
  /// it, again; until then the camera stays dark, never in clear.
  void _cameraCryptorMoved(String peerId, RTCPeerConnection pc) {
    if (_camMarks[peerId] == true || !identical(_peerConnections[peerId], pc)) {
      return;
    }
    _camRebuildDue.add(peerId);
    if (_camRebuildBeat.containsKey(peerId)) return;
    _vcLog('[HOLLOW-VC] $peerId: camera cryptor moved and the peer keeps its '
        'own on the old section; rebuilding the leg');
    _armCameraRebuild(peerId, pc);
  }

  /// Rebuilds once the leg is settled (an answer still owed to the old leg
  /// would otherwise land on the fresh one) and its spacing allows, then
  /// checks again until a fresh leg ends the need.
  void _armCameraRebuild(String peerId, RTCPeerConnection pc, [Duration? after]) {
    _camRebuildBeat[peerId] = Timer(after ?? cameraRebuildBeat, () {
      _camRebuildBeat.remove(peerId);
      if (!isActive ||
          !identical(_peerConnections[peerId], pc) ||
          isChannelParticipant?.call(peerId) == false) {
        return;
      }
      if (!_settled(peerId, pc)) {
        _armCameraRebuild(peerId, pc);
        return;
      }
      // A rebuild under way would refuse this one: wait it out unspent.
      final wait = _legRebuildLeft(peerId) ?? _cameraRebuilds.admit(peerId);
      if (wait != Duration.zero) {
        _vcLog('[HOLLOW-VC] $peerId: next camera leg rebuild in '
            '${wait.inSeconds}s');
        _armCameraRebuild(peerId, pc, wait);
        return;
      }
      unawaited(_rebuildLeg(peerId).catchError((_) {}).whenComplete(() {
        // Asked of the peer (it dials) and not yet answered: ask again.
        if (identical(_peerConnections[peerId], pc) &&
            !_camRebuildBeat.containsKey(peerId)) {
          _armCameraRebuild(peerId, pc);
        }
      }));
    });
  }

  /// What a remote description says about the leg beyond its media.
  void _noteRemoteSdp(String peerId, String sdp) {
    _fwdIn[peerId] = _forwardsIn(peerId, sdp);
    _camMarks[peerId] = sdpMarksCameraSframe(sdp);
  }

  Future<void> _handleRemoteVideoTrack(
    String peerId,
    RTCTrackEvent event,
    RTCPeerConnection pc,
  ) async {
    _vcLog('[HOLLOW-VC] Received video track from $peerId');
    // Before any renderer: the decryptor moves onto the receiver carrying it.
    await _enableSframeReceiverVideo(peerId, pc, receiver: event.receiver);

    MediaStream stream;
    bool isSynthetic;
    if (event.streams.isNotEmpty) {
      stream = event.streams.first;
      isSynthetic = false;
    } else {
      // Windows/libwebrtc quirk: streams can be empty. Create a synthetic one.
      stream = await createLocalMediaStream('video-$peerId');
      stream.addTrack(event.track);
      isSynthetic = true;
    }

    await _dropRemoteVideo(peerId, pc);
    final renderer = RTCVideoRenderer();
    await renderer.initialize();
    // The safety net may have made one of its own meanwhile.
    await _dropRemoteVideo(peerId, pc);

    // The peer may have LEFT while we awaited initialize(): closePeer would
    // already have cleared this peer's maps, so storing a renderer now would
    // orphan it. Dispose what we just built and bail.
    if (!identical(_peerConnections[peerId], pc)) {
      _vcLog('[HOLLOW-VC] $peerId left during video track setup — discarding orphan renderer/stream');
      try {
        await renderer.dispose();
      } catch (_) {}
      if (isSynthetic) {
        try {
          await stream.dispose();
        } catch (_) {}
      }
      return;
    }

    renderer.srcObject = stream;
    _remoteVideoRenderers[peerId] = renderer;
    _remoteVideoStreams[peerId] = stream;
    _remoteVideoStreamSynthetic[peerId] = isSynthetic;
    await _showRemoteVideo(peerId, renderer);
  }

  /// Takes down what the leg [pc] shows of [peerId]; the picture of a leg that
  /// replaced it stays.
  Future<void> _dropRemoteVideo(String peerId, RTCPeerConnection pc) async {
    if (!identical(_peerConnections[peerId], pc)) return;
    final renderer = _remoteVideoRenderers.remove(peerId);
    // Only dispose the stream if we own it (synthetic). libwebrtc-owned
    // streams throw MediaStreamDisposeFailed when disposed from Dart.
    final stream = _remoteVideoStreams.remove(peerId);
    final synthetic = _remoteVideoStreamSynthetic.remove(peerId) ?? false;
    if (renderer != null) {
      renderer.srcObject = null;
      await renderer.dispose();
    }
    if (stream != null && synthetic) {
      try {
        await stream.dispose();
      } catch (e) {
        _vcLog('[HOLLOW-VC] Old stream dispose failed for $peerId (non-fatal): $e');
      }
    }
  }

  /// Hands [renderer] to the provider once it has had a beat to draw a frame,
  /// unless its leg closed meanwhile and disposed it.
  Future<void> _showRemoteVideo(
      String peerId, RTCVideoRenderer renderer) async {
    await Future.delayed(const Duration(milliseconds: 100));
    if (identical(_remoteVideoRenderers[peerId], renderer)) {
      onRemoteVideoChanged?.call(peerId, renderer);
    }
  }

  /// Sets the SFrame key and enables encryption on all existing PCs, when
  /// the MLS epoch key arrives or changes.
  Future<void> setSframeKey(int epoch, Uint8List key) async {
    if (frameCryptor == null) return;
    final stuck = await frameCryptor!.rotateKey(epoch % 16, key);
    // A copy: legs land and close under these awaits. One that lands seals
    // itself, now that there is a key.
    for (final entry in _peerConnections.entries.toList()) {
      final peerId = entry.key;
      final pc = entry.value;
      if (!identical(_peerConnections[peerId], pc)) continue;
      await _enableSframeReceiver(peerId, pc);
      // Also enable for video if camera is on.
      if (_isCameraOn) {
        await _enableSframeSenderVideo(peerId, pc);
      }
      if (_remoteVideoRenderers.containsKey(peerId)) {
        await _enableSframeReceiverVideo(peerId, pc);
      }
      await _bindForwardedReceivers(peerId, pc);
      // [_sendMicTo] sealed it before the key; a sender that came another way
      // is sealed here, behind the lock, or a switch under way loses its
      // cryptor.
      final sealed =
          frameCryptor?.sealedKinds(peerId).contains('audio') ?? true;
      // One left on the old key is heard by nobody: a fresh one, like after a
      // failed seal.
      final deaf = stuck.contains('$peerId:audio');
      if (!sealed || deaf) {
        await _withMic('seal', () async {
          final sender = await _micSenderTo(peerId, pc);
          if (sender == null) return;
          deaf
              ? await _takeMicOff(peerId, pc, sender)
              : await _sealMicTo(peerId, pc, sender);
        });
      }
    }
    // Not awaited: the camera's lock may wait for a person at a prompt.
    if (_cameraAwaitsKey.isNotEmpty) {
      unawaited(_withCamera(() async {
        final waiting = _cameraAwaitsKey.toList();
        _cameraAwaitsKey.clear();
        for (final peerId in waiting) {
          final pc = _peerConnections[peerId];
          if (pc != null) await _bringCameraLocked(peerId, pc);
        }
      }).catchError((Object e) =>
          _vcLog('[HOLLOW-VC] The camera did not follow the key: $e')));
    }
    await _forwardGossipSources();
    _vcLog('[HOLLOW-VC] SFrame key set for epoch $epoch, enabled on ${_peerConnections.length} PCs');
  }

  /// Heal step 1: drop + re-enable [peerId]'s receiver cryptors (audio, and
  /// video when a renderer exists) and re-assert the key index. Fixes cryptors
  /// wedged on a dead transceiver or a stale index without touching the PC.
  Future<void> rebindReceiversFor(String peerId) async {
    final pc = _peerConnections[peerId];
    if (pc == null || frameCryptor == null) return;
    await _rebindSframeReceiver(peerId, pc, null);
    await _bindForwardedReceivers(peerId, pc, fresh: true);
    if (_remoteVideoRenderers.containsKey(peerId)) {
      try {
        await frameCryptor!.disableReceiver(peerId, kind: 'video');
        await _enableSframeReceiverVideo(peerId, pc);
        await frameCryptor!
            .setKeyIndexForPeer(peerId, frameCryptor!.currentKeyIndex);
      } catch (e) {
        _vcLog('[HOLLOW-VC] SFrame video receiver rebind failed for $peerId: $e');
      }
    }
  }

  Future<void> closeAll() async {
    _vcLog('[HOLLOW-VC] Closing all connections');
    _sessionGen++;
    _stopVadTimer();
    // Before the mic stream is stopped below: the loopback sends its track.
    _aloneMeterOff = true;
    await _aloneMeter.shutdown();
    if (!_localAudioSettled.isCompleted) _localAudioSettled.complete();
    _localAudioSettled = Completer<void>();
    _connecting.clear();
    _departures.clear();
    for (final t in _legRedial.values) {
      t.cancel();
    }
    _legRedial.clear();
    _legRebuiltAt.clear();
    for (final t in [..._forcedRebuildRetry.values, ..._peerVoiceWatch.values]) {
      t.cancel();
    }
    _forcedRebuildRetry.clear();
    _peerVoiceWatch.clear();
    for (final t in _camRebuildBeat.values) {
      t.cancel();
    }
    _camRebuildBeat.clear();
    _camRebuildDue.clear();
    _camMarks.clear();
    _forcedRebuilds.clear();
    _cameraRebuilds.clear();
    _micHeals.clear();
    _cameraLegs.clear();
    _cameraRungs.clear();
    _cameraAwaitsKey.clear();
    _camera.callEnded();
    _blur.ended();
    _flipped = false;
    // Stop camera stream directly (no renegotiation — we're closing everything).
    if (_localVideoStream != null) {
      _blur.released(_localVideoStream!);
      for (final track in _localVideoStream!.getTracks()) {
        await track.stop();
      }
      await _localVideoStream!.dispose();
      _localVideoStream = null;
      noteCameraClosed();
    }
    _isCameraOn = false;

    for (final peerId in _peerConnections.keys.toList()) {
      await closePeer(peerId);
    }
    _micTries.clear();
    // After the legs: one still open would be raised on the way out.
    _peerVolumes.clear();
    _isDeafened = false;
    if (_localAudioStream != null) {
      for (final track in _localAudioStream!.getTracks()) {
        await track.stop();
      }
      await _localAudioStream!.dispose();
      _localAudioStream = null;
    }

    for (final renderer in _remoteVideoRenderers.values) {
      renderer.srcObject = null;
      await renderer.dispose();
    }
    _remoteVideoRenderers.clear();
    for (final entry in _remoteVideoStreams.entries) {
      final synthetic = _remoteVideoStreamSynthetic[entry.key] ?? false;
      if (synthetic) {
        try {
          await entry.value.dispose();
        } catch (e) {
          _vcLog('[HOLLOW-VC] Stream dispose failed for ${entry.key} (non-fatal): $e');
        }
      }
    }
    _remoteVideoStreams.clear();
    _remoteVideoStreamSynthetic.clear();

    _isMuted = false;
    Helper.setCaptureMuted(false).catchError((_) {});
    _serverId = null;
    _channelId = null;
    _speakingPeers.clear();
    _prevEnergy.clear();
    _localSpeakingDetector.reset();
    _gossipSources.clear();
    _fwdOut.clear();
    _fwdIn.clear();
    _fwdSilent.clear();
    _fwdWanted.clear();
    _wantSent.clear();
    _redirect.reset();
    _wantsTimer?.cancel();
    _legGraceTimer?.cancel();
    _legAwaited.clear();
    _fwdReneg.cancelAll();
    _pendingCameraReneg.clear();
    _pendingMicReneg.clear();
    _gossipMode = false;
    _gossipNeighbors = {};
    await frameCryptor?.dispose();
    frameCryptor = null;
  }

  // ---------------------------------------------------------------
  //  Audio controls
  // ---------------------------------------------------------------

  void setMuted(bool muted) {
    // Tell the capture processor first (process-global, harmless without a
    // stream): the dynamic servo FREEZES while muted so it cannot adapt to
    // room bleed and bury the voice on unmute, since the APM keeps
    // processing real mic input while the track is disabled.
    Helper.setCaptureMuted(muted).catchError((_) {});
    // Kept before the mic opens too, so a muted join never records.
    _isMuted = muted;
    unawaited(_reconcileAloneMeter());
    if (_localAudioStream == null) {
      _vcLog('[HOLLOW-VC] setMuted($muted) recorded, no local stream yet');
      return;
    }
    for (final stream in {
      _localAudioStream!,
      ..._leavingMics,
      ..._keptMics.values,
    }) {
      for (final track in stream.getAudioTracks()) {
        track.enabled = !_isMuted;
      }
    }
    _vcLog('[HOLLOW-VC] setMuted($muted) applied to '
        '${_localAudioStream!.getAudioTracks().length} track(s)');
    // Not while someone hears us: push-to-talk comes here on every press.
    if (!_isMuted && !_heardBySomeone) {
      for (final tries in _micTries.values.toList()) {
        tries.restart();
      }
    }
  }

  /// Mutes or unmutes all incoming remote audio (deafen).
  ///
  /// Every peer is handled independently: in a mesh, one connection that
  /// cannot be silenced (a closing PC) must not abandon the peers after it,
  /// leaving some voices playing while others go quiet.
  Future<void> setDeafened(bool deafened) async {
    _isDeafened = deafened;
    // Side by side: a leg slow to answer holds up nobody else's silence.
    await Future.wait([
      for (final peerId in _peerConnections.keys.toList())
        _refreshVolume(peerId, 'deafen $deafened'),
    ]);
  }

  /// Applies new voice chain settings live. When the chain's noise
  /// suppression flips, WebRTC's own NS (a capture constraint) flips with it:
  /// in a session the mic is re-captured, and the mesh swap plus
  /// renegotiation happen internally, unlike the DM service's caller
  /// contract.
  Future<void> updateVoiceChain(VoiceChainSettings settings) async {
    final wasWebrtcNs = _wantWebrtcNs;
    voiceChain = settings;
    // Judged now, not after the native hop: a change that lands meanwhile
    // flips it back, and each flip owns its re-capture.
    final flipped = _wantWebrtcNs != wasWebrtcNs;
    try {
      if (!await VoiceChainNative.apply(settings)) {
        _vcLog('[HOLLOW-VC] Voice chain refused the settings');
      }
    } catch (e) {
      _vcLog('[HOLLOW-VC] Voice chain update failed: $e');
    }
    _vcLog('[HOLLOW-VC] Updated voice chain: preset=${settings.preset.wire} '
        'ns=${settings.ns.on}');
    if (!flipped) return;
    if (_localAudioStream == null) return;
    await _recaptureMic(_capturedAudioInputDeviceId);
  }

  /// Turns the chain's noise suppression on or off, keeping the rest; see
  /// [updateVoiceChain].
  Future<void> updateNoiseSuppression(bool on) => updateVoiceChain(
      voiceChain.edit((s) => s.copyWith(ns: s.ns.copyWith(on: on))));

  /// Post-start safety net: if the chain reports its noise suppression cannot
  /// run here while WebRTC NS is off, re-arm WebRTC NS and re-capture. See
  /// voice_service.reconcileVoiceChain.
  Future<void> reconcileVoiceChain() async {
    Map<String, dynamic> level;
    try {
      level = await Helper.getCaptureLevel();
    } catch (_) {
      return;
    }
    _noteVoiceChain(level);
    if (!voiceChain.ns.on || _nsFallbackOn) return;
    if (!VoiceChainNative.noiseSuppressionDown(level)) return;
    _nsFallbackOn = true;
    _vcLog('[HOLLOW-VC] Voice chain noise suppression cannot run here; '
        'falling back to WebRTC NS');
    if (_localAudioStream == null) return;
    await _recaptureMic(_capturedAudioInputDeviceId);
  }

  /// Records the chain's state and logs the reading when it moved; see the
  /// twin in voice_service.dart.
  void _noteVoiceChain(Map<String, dynamic> level) {
    lastVoiceChainState = VoiceChainNative.voiceOf(level)?['state'] as String?;
    final key = VoiceChainNative.stateKey(level);
    if (key == _lastVoiceChainKey) return;
    _lastVoiceChainKey = key;
    _vcLog('[HOLLOW-VC] Voice chain: ${VoiceChainNative.describe(level)}');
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
      _vcLog('[HOLLOW-VC] Voice chain at capture: '
          '${VoiceChainNative.describe(level)} (webrtcNsFallback=$_nsFallbackOn, '
          'waited ${waited.elapsedMilliseconds} ms)');
    } catch (e) {
      _vcLog('[HOLLOW-VC] Voice chain sync failed: $e');
    }
  }

  /// Records how loud [peerId] is heard; while deafened it is only recorded,
  /// and un-deafening applies it.
  Future<void> setRemoteVolume(String peerId, double volume) async {
    _peerVolumes[peerId] = volume;
    if (_isDeafened) return;
    await _refreshVolume(peerId, 'slider');
  }

  /// The volume [peerId]'s own voices play at right now.
  double _wantedVolume(String peerId) =>
      _isDeafened ? 0.0 : (_peerVolumes[peerId] ?? 1.0);

  final Expando<RemoteAudioGuard> _audioGuards = Expando('audioGuard');

  /// A leg plays, and applies every description, through its connection's one
  /// guard.
  RemoteAudioGuard _audioGuard(String peerId, RTCPeerConnection pc) =>
      _audioGuards[pc] ??= RemoteAudioGuard(pc,
          volumeOf: (r) => _receiverVolume(peerId, r),
          name: peerId,
          cryptors: () => frameCryptor,
          kindOf: (r) {
            final origin = _fwdIn[peerId]?[r.track?.id];
            return origin == null ? 'audio' : forwardCryptorKind(origin);
          },
          onUnopened: (keyed) => _onVoiceUnopened(peerId, keyed),
          log: _vcLog);

  /// A voice waits for a room key that has not come.
  void Function()? onVoiceKeyless;

  /// Into the same ladder as a decryptor that fails; it is also made again on
  /// every beat, since the ladder gives up on a peer in the end.
  void _onVoiceUnopened(String peerId, bool keyed) {
    final pc = _peerConnections[peerId];
    if (pc == null) return;
    if (!keyed) {
      onVoiceKeyless?.call();
      return;
    }
    unawaited(_rebindSframeReceiver(peerId, pc, null));
    frameCryptor?.onCryptorStateChanged?.call(
        peerId, 'audio', true, FrameCryptorState.FrameCryptorStateInternalError);
  }

  @visibleForTesting
  RemoteAudioGuard? debugAudioGuard(String peerId) {
    final pc = _peerConnections[peerId];
    return pc == null ? null : _audioGuard(peerId, pc);
  }

  /// Brings every voice of [peerId]'s leg to the volume it should play at.
  Future<bool> _refreshVolume(String peerId, String why) async {
    final pc = _peerConnections[peerId];
    if (pc == null) return true;
    final ok = await _audioGuard(peerId, pc).refreshVolumes();
    _vcLog('[HOLLOW-VC] Volume ${_wantedVolume(peerId).toStringAsFixed(2)} '
        'for $peerId ($why)${ok ? '' : ', not on every voice'}');
    return ok;
  }

  /// The volume one received voice of [peerId]'s leg plays at right now.
  /// A forward takes deafen and its silence, never the forwarder's slider.
  double _receiverVolume(String peerId, RTCRtpReceiver r) {
    if (!_isFwdReceiver(peerId, r)) return _wantedVolume(peerId);
    final silent = _fwdSilent[peerId]?.contains(r.track?.id) ?? false;
    return silent || _isDeafened ? 0.0 : 1.0;
  }

  /// [_receiverVolume], or 0 for a voice whose sender its leg does not name.
  double _volumeNow(String peerId, RTCRtpReceiver r) {
    final pc = _peerConnections[peerId];
    return pc == null ? 0.0 : _audioGuard(peerId, pc).volumeNow(r);
  }

  /// Moves every received voice to the Windows entire-screen share redirect
  /// (a child process the share capture excludes), each at the volume it
  /// plays at now. Incremental. Returns the child's pid to exclude, 0 when
  /// nothing moved.
  Future<int> startVoiceRedirect() async {
    final arm = _redirect.begin();
    final voices = <(String, RTCRtpReceiver)>[];
    for (final entry in _peerConnections.entries.toList()) {
      try {
        for (final r in await _audioGuard(entry.key, entry.value).voices()) {
          voices.add((entry.key, r));
        }
      } catch (e) {
        _vcLog('[HOLLOW-VC] Voice redirect skipped ${entry.key}: $e');
      }
    }
    // Volumes are read after the last await, so a deafen or slider that
    // lands later is the one native keeps.
    final pid = await Helper.voiceRedirectStart([
      for (final (peerId, r) in voices)
        (receiver: r, volume: _volumeNow(peerId, r)),
    ]);
    final held = _redirect.finish(arm, armed: pid != 0);
    // A session that closed meanwhile: the share's own disarm takes it back.
    if (held == null) return pid;
    if (pid == 0) {
      // Native may still hold voices silent for a child it lost; the share
      // falls back to excluding hollow.exe and never stops the redirect.
      await stopVoiceRedirect();
      _vcLog('[HOLLOW-VC] Voice redirect not armed');
      return 0;
    }
    final named = {for (final (peerId, r) in voices) (peerId, r.receiverId)};
    final late = [
      for (final (peerId, r) in held)
        if (named.add((peerId, r.receiverId))) (peerId, r),
    ];
    if (late.isNotEmpty) {
      await Helper.voiceRedirectStart([
        for (final (peerId, r) in late)
          (receiver: r, volume: _volumeNow(peerId, r)),
      ]);
    }
    final volumes = [
      for (final (peerId, r) in [...voices, ...late])
        _volumeNow(peerId, r).toStringAsFixed(2),
    ];
    _vcLog('[HOLLOW-VC] Voice redirect armed (${volumes.length} voice(s) at '
        'volumes ${volumes.join(',')})');
    return pid;
  }

  /// Ends the share redirect and puts each voice back at the volume it
  /// should play at: the redirect's own restore is not trusted to know
  /// deafen or a slider.
  Future<void> stopVoiceRedirect() async {
    _redirect.reset();
    await Helper.voiceRedirectStop();
    final legs = _peerConnections.keys.toList();
    await Future.wait(
        [for (final peerId in legs) _refreshVolume(peerId, 'share ended')]);
    _vcLog('[HOLLOW-VC] Voice redirect stopped (${legs.length} leg(s) back)');
  }

  /// A voice that arrives during an entire-screen share would otherwise play
  /// from hollow.exe straight into the shared audio.
  void _redirectNewVoice(String peerId, RTCRtpReceiver? receiver) {
    if (receiver == null || !_redirect.admit((peerId, receiver))) return;
    unawaited(Helper.voiceRedirectStart(
        [(receiver: receiver, volume: _volumeNow(peerId, receiver))]));
  }

  // Camera (video) controls

  /// Starts capturing the camera and adds the video track to all existing
  /// PCs, returning the local stream for the provider's renderer. Serialized
  /// against stopCamera (shared [_cameraLock]) so a stop then start cannot
  /// race two V4L2 capturers on the same device. [withoutBlur] = the person's
  /// own press for no blur in this room.
  Future<MediaStream?> startCamera({bool withoutBlur = false}) async {
    final gen = _sessionGen;
    if (withoutBlur) await _blur.waive();
    return _withCamera(() => _startCameraInner(gen));
  }

  /// While [away] no camera opens, and one that runs or is being opened is
  /// closed (R-ME-30). A return that comes first leaves the camera running.
  Future<void> setAway(bool away) async {
    _away = away;
    if (!away) return;
    await _withCamera(() async {
      if (_away) await _stopCameraInner();
    });
  }

  /// Runs [body] once every earlier use of the camera is done.
  Future<T> _withCamera<T>(Future<T> Function() body) async {
    final prev = _cameraLock;
    final completer = Completer<void>();
    _cameraLock = completer.future;
    try {
      try {
        await prev;
      } catch (_) {}
      return await body();
    } finally {
      completer.complete();
    }
  }

  Future<MediaStream?> _startCameraInner(int gen) async {
    if (gen != _sessionGen) return null;
    if (_isCameraOn) return _localVideoStream;

    // LINUX: with the device still open from an earlier startCamera this
    // session (stopCamera keeps it open to avoid the V4L2 reopen race),
    // resume the existing track instead of reopening /dev/video*.
    if (CameraLane.deviceStaysOpen && _localVideoStream != null) {
      if (!await _blur.confirm() || gen != _sessionGen) return null;
      await _resumeLinuxCameraTrack();
    }

    if (_localVideoStream == null) {
      if (!await _captureCameraStream(gen)) return null;
    }

    final stream = _localVideoStream;
    if (stream == null || stream.getVideoTracks().isEmpty) return null;

    if (!await _addCameraTrackToPeers(stream)) {
      // Never sent in clear: off on every leg, and the toggle stays off.
      await _stopCameraInner();
      return null;
    }

    return _localVideoStream;
  }

  /// Linux resume path for [_startCameraInner]: re-enable the still-open
  /// V4L2 track, or dispose a trackless leftover stream so capture reruns.
  Future<void> _resumeLinuxCameraTrack() async {
    final existing = _localVideoStream!.getVideoTracks().firstOrNull;
    if (existing != null) {
      existing.enabled = true;
      _blur.running = true;
      _isCameraOn = true;
      _vcLog('[HOLLOW-VC] Camera resumed (Linux: reused open device)');
      // Fall through to the add-track-to-PCs + reneg loop in the caller.
    } else {
      _blur.released(_localVideoStream!);
      await _localVideoStream!.dispose();
      _localVideoStream = null;
    }
  }

  /// Captures the camera into [_localVideoStream] for [_startCameraInner].
  /// False when getUserMedia fails, leaving the camera off.
  Future<bool> _captureCameraStream(int gen) async {
    await _camera.refresh(cameraModeFor);
    final device = preferredCameraDeviceId;
    final target = _camera.modeToOpen(_cameraKey(device));
    final opened = await _openCamera(gen, device,
        [target, const CameraMode(CameraResolution.p480)],
        refusal: CameraBlurProblem.notStarted);
    if (opened == null) {
      _isCameraOn = false;
      return false;
    }
    _adoptCamera(opened, device, asked: target);
    _isCameraOn = true;
    _vcLog('[HOLLOW-VC] Camera started at ${opened.mode}');
    return true;
  }

  /// What [CameraLane] knows a camera by.
  String _cameraKey(String? deviceId) =>
      deviceId ?? (_useFrontCamera ? 'front' : 'back');

  /// Opens the camera in the first of [modes] it takes. Null when it takes
  /// none, or the room was left meanwhile. EVERY camera capture of a room goes
  /// through here. [refusal] = what a camera that will not blur means for the
  /// person here.
  Future<OpenedCamera?> _openCamera(
      int gen, String? deviceId, List<CameraMode> modes,
      {required CameraBlurProblem refusal}) async {
    await _blur.refresh(cameraBlurFor,
        starting: refusal == CameraBlurProblem.notStarted);
    if (gen != _sessionGen) return null;
    _blur.wanted ? _camera.blurStarts() : _camera.blurOff();
    final (camera: opened, :noBlur) = await openCameraCapture(
      blur: _blur,
      modes: modes,
      deviceId: deviceId,
      front: _useFrontCamera,
      maxFps: _camera.captureFps,
      current: () => gen == _sessionGen && !_away,
      log: (line) => _vcLog('[HOLLOW-VC] $line'),
    );
    if (noBlur && gen == _sessionGen) _blur.refused(refusal);
    if (gen == _sessionGen || opened == null) return opened;
    await _freeCapture(opened.stream);
    return null;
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

  /// Legs our camera is kept off until the room has a key.
  final Set<String> _cameraAwaitsKey = {};

  /// Puts the camera on a new sender of [peerId]'s leg, sealed first and then
  /// VP8 only, for a renegotiation still to come. False when it could not be
  /// sealed and is off the leg again; null while there is no key: the leg gets
  /// it with the key ([setSframeKey]).
  ///
  /// EVERY camera sender of a room is made here, under [_withCamera].
  Future<bool?> _sendCameraTo(
      String peerId, RTCPeerConnection pc, MediaStream stream) async {
    if (frameCryptor?.isEnabled != true) {
      _cameraAwaitsKey.add(peerId);
      return null;
    }
    final track = stream.getVideoTracks().first;
    final sealed = await _whileSealing(pc, () async {
      await pc.addTrack(track, stream);
      return _enableSframeSenderVideo(peerId, pc, fresh: true);
    });
    if (!sealed) return false;
    // Desktop builds otherwise advertise H.265/AV1 payload types that break
    // the iOS answerer, and Apple's H.264 profile does not decode on Windows.
    if (track.id != null) await _preferVp8ForVideoTrackOnPc(pc, track.id!);
    return true;
  }

  /// Adds the freshly enabled camera track to every mesh PC and renegotiates
  /// the stable ones; the rest queue via [_pendingCameraReneg]. False when a
  /// leg's sender could not be sealed: that leg never offers it.
  Future<bool> _addCameraTrackToPeers(MediaStream stream) async {
    for (final entry in _peerConnections.entries.toList()) {
      final peerId = entry.key;
      final pc = entry.value;

      final sigState = pc.signalingState;
      if (sigState != RTCSignalingState.RTCSignalingStateStable) {
        _vcLog('[HOLLOW-VC] Skipping camera reneg for $peerId — state: $sigState (will reneg after stable)');
        _pendingCameraReneg.add(peerId);
        continue;
      }

      final sent = await _sendCameraTo(peerId, pc, stream);
      if (sent == null) continue;
      if (!sent) return false;
      _cameraOnLeg(peerId, pc);

      await _sendRenegotiationOffer(peerId);
    }
    return true;
  }

  /// Stop camera and remove video track from all PCs. Serialized against
  /// startCamera via [_cameraLock].
  Future<void> stopCamera() => _withCamera(_stopCameraInner);

  Future<void> _stopCameraInner() async {
    if (!_isCameraOn) return;
    _isCameraOn = false;

    await _removeVideoSendersFromPeers();

    // Stop and dispose the camera stream, EXCEPT on Linux, where closing the
    // V4L2 device and reopening it on the next startCamera races the
    // libwebrtc CaptureThread and ABORTS the process. There the device stays
    // open with the track paused for the whole session and is released once
    // in closeAll(), where nothing reopens after.
    await _releaseOrPauseCameraStream();

    // LINUX V4L2 RACE: StopCapture() does not join its CaptureThread, so
    // dispose() returns while the OS thread still holds /dev/video0. Settle
    // here, inside the _cameraLock critical section, so the next
    // startCamera cannot reopen the device mid-teardown.
    if (CameraLane.deviceStaysOpen) {
      await Future<void>.delayed(const Duration(milliseconds: 350));
    }
  }

  /// Removes every PC's video sender and renegotiates the stable ones, the
  /// camera-off half of the addTrack/removeTrack cycle. The section it leaves
  /// is judged and stopped at that offer, like a retired mic's. Without
  /// [offer] the camera comes back before the next one.
  Future<void> _removeVideoSendersFromPeers({bool offer = true}) async {
    _cameraLegs.clear();
    _cameraRungs.clear();
    for (final entry in _peerConnections.entries.toList()) {
      final peerId = entry.key;
      final pc = entry.value;
      try {
        final senders = await pc.getSenders();
        for (final sender in senders) {
          if (sender.track?.kind == 'video') {
            _sectionBook(pc).retired.add(sender.senderId);
            await pc.removeTrack(sender);
          }
        }
        final sigState = pc.signalingState;
        if (offer && sigState == RTCSignalingState.RTCSignalingStateStable) {
          await _sendRenegotiationOffer(peerId);
        }
      } catch (e) {
        _vcLog('[HOLLOW-VC] Error removing video sender for $peerId: $e');
      }
    }
  }

  /// Camera-off stream teardown: a full stop and dispose everywhere except
  /// Linux, where the V4L2 device stays open with the track paused.
  Future<void> _releaseOrPauseCameraStream() async {
    if (_localVideoStream == null) return;
    if (CameraLane.deviceStaysOpen) {
      final track = _localVideoStream!.getVideoTracks().firstOrNull;
      if (track != null) track.enabled = false;
      _blur.running = false;
      _vcLog('[HOLLOW-VC] Camera paused (Linux: device kept open)');
    } else {
      _blur.released(_localVideoStream!);
      for (final track in _localVideoStream!.getTracks()) {
        await track.stop();
      }
      await _localVideoStream!.dispose();
      _localVideoStream = null;
      noteCameraClosed();
      _camera.closed();
      _vcLog('[HOLLOW-VC] Camera stopped');
    }
  }

  /// Local camera facing (true = front); the UI mirrors only the front
  /// preview.
  bool get useFrontCamera => _useFrontCamera;

  /// Switches front/back camera and returns the new facing from the NATIVE
  /// side: with more than two cameras a blind toggle drifts out of sync.
  Future<bool> switchCamera() => _withCamera(() async {
        final track = _localVideoStream?.getVideoTracks().firstOrNull;
        if (!_isCameraOn || track == null) return _useFrontCamera;
        _useFrontCamera =
            await _blur.flipping(() => Helper.switchCamera(track));
        _vcLog('[HOLLOW-VC] Camera switched, front=$_useFrontCamera');
        if (_camera.openedMode != null) {
          _flipped = true;
          _camera.flipped(_cameraKey(null));
          _followLadder();
        }
        return _useFrontCamera;
      });

  /// The running camera was flipped, so it is no longer the device it was
  /// opened by.
  bool _flipped = false;

  /// The saved mode changed. A smaller one is a smaller ladder at once; a
  /// bigger one than the camera runs in opens it again, except on Linux,
  /// where it waits for the next room.
  Future<void> setCameraMode(CameraMode mode) async {
    _camera.choose(mode);
    if (_isCameraOn) _followLadder();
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
    if (_isCameraOn) _followLadder();
    _slowOrFreeCamera();
  }

  /// Behind the lock, so a camera being opened right now is judged as well.
  void _slowOrFreeCamera() {
    if (CameraLane.deviceStaysOpen) return;
    unawaited(_withCamera(_reopenCamera).catchError((Object e) =>
        _vcLog('[HOLLOW-VC] Another frame rate for the blur: $e')));
  }

  /// True when something is done about the filter's speed.
  bool _takeBlurAdvice(CameraAdvice advice) {
    if (advice == CameraAdvice.none || !_isCameraOn) return false;
    _followLadder();
    if (advice == CameraAdvice.reopen) _slowOrFreeCamera();
    return true;
  }

  /// Opens the running camera again in the mode it should have, back in the
  /// old one when it refuses, off when it takes neither.
  Future<void> _reopenCamera() async {
    final old = _localVideoStream;
    final before = _camera.openedMode;
    if (!_isCameraOn || old == null || before == null || !_camera.needsReopen) {
      return;
    }
    final gen = _sessionGen;
    final device = _flipped ? null : _capturedCameraDeviceId;
    final target = _camera.modeToOpen(_cameraKey(device));
    _vcLog('[HOLLOW-VC] Opening the camera again: $before to $target');
    // One camera cannot run in two modes, and native keeps a capture alive
    // while a sender or a renderer holds its track.
    _localVideoStream = null;
    onLocalCamera?.call(null);
    await _removeVideoSendersFromPeers(offer: false);
    await _freeCapture(old);
    final opened = await _openCamera(gen, device, [target, before],
        refusal: CameraBlurProblem.stopped);
    if (gen != _sessionGen) return;
    if (opened == null) {
      _vcLog('[HOLLOW-VC] The camera did not open again, turning it off');
      _isCameraOn = false;
      _camera.closed();
      await _removeVideoSendersFromPeers();
      onCameraLost?.call();
      return;
    }
    _adoptCamera(opened, device, asked: target);
    await _swapVideoSendersTo(opened.stream);
    if (gen == _sessionGen) onLocalCamera?.call(opened.stream);
  }

  /// Our camera went onto [peerId]'s leg, on a new sender.
  void _cameraOnLeg(String peerId, RTCPeerConnection pc) {
    if (!identical(_peerConnections[peerId], pc)) return;
    _cameraLegs.add(peerId);
    _followLadder(started: peerId);
  }

  void _cameraOffLeg(String peerId) {
    _cameraRungs.remove(peerId);
    if (_cameraLegs.remove(peerId)) _followLadder();
  }

  /// Hands every leg carrying the camera the ladder for its viewers now;
  /// [started] is the one whose sender is new.
  void _followLadder({String? started}) {
    final ladder = cameraLadderNow;
    for (final leg in _cameraLegs) {
      final watch = _linkWatch[leg];
      if (watch == null) {
        unawaited(applyVideoRungFor(leg, cameraStartRung(ladder)));
      } else if (leg == started) {
        watch.cameraStarted(ladder);
      } else {
        watch.setLadder(ladder);
      }
    }
  }

  /// Holds [peerId]'s sender to its rung again once a negotiation settled:
  /// what was set before that never reached native, and an unheld 1080p
  /// sender takes the uplink from the voice.
  void _holdCameraRung(String peerId) {
    final rung = _cameraRungs[peerId];
    if (rung != null) unawaited(applyVideoRungFor(peerId, rung));
  }

  Future<void> _noteCameraReading(String peerId, CameraReading reading) async {
    if (!_isCameraOn || !_cameraLegs.contains(peerId)) return;
    final advice = _camera.note(peerId, reading, _cameraRungs);
    if (advice == CameraAdvice.none) return;
    _followLadder();
    if (advice == CameraAdvice.reopen && !CameraLane.deviceStaysOpen) {
      await _withCamera(_reopenCamera);
    }
  }

  // Live device switching (Settings picker changed mid-session)

  /// Device id the live audio stream was captured from; dedup guard against
  /// duplicate provider listeners firing the same switch twice.
  String? _capturedAudioInputDeviceId;
  /// Device id the live camera stream was actually captured from.
  String? _capturedCameraDeviceId;

  /// Live mid-session microphone switch across the whole mesh: captures a
  /// fresh stream, swaps every PC's audio sender via removeTrack + addTrack
  /// (NEVER replaceTrack, which fails silently on Windows libwebrtc),
  /// re-binds SFrame per peer and renegotiates each stable PC. VAD needs no
  /// attention: it reads whatever track the PCs are currently sending.
  Future<void> setAudioInputDevice(String? deviceId) async {
    preferredAudioInputDeviceId = deviceId;
    if (_localAudioStream == null) return; // next session uses it
    if (_capturedAudioInputDeviceId == deviceId) return; // already live
    await _recaptureMic(deviceId);
  }

  /// Re-captures run one at a time: two interleaved swaps (a quick noise
  /// suppression on/off) each found the old sender, and a leg kept TWO live
  /// mic senders, heard twice by the peer (#176).
  Future<void> _micSwapLock = Future<void>.value();

  /// Shared live mic re-capture, for a device switch OR an NS-constraint
  /// flip. Swaps every PC in the mesh and renegotiates internally.
  Future<void> _recaptureMic(String? deviceId) {
    final seq = ++_micSwapsQueued;
    return _withMic('re-capture', () => _recaptureMicNow(deviceId, seq));
  }

  /// How long one swap or heal may hold [_micSwapLock]: a native step that
  /// never answers (the #176 soak froze inside a re-offer) must not stop every
  /// later re-capture, slider and engine change behind it.
  @visibleForTesting
  static Duration micSwapBound = const Duration(seconds: 20);

  Future<void> _releasedAfter(Future<Object?> run, String what) => run
          .then<void>((_) {})
          .timeout(micSwapBound, onTimeout: () {
        _vcLog('[HOLLOW-VC] A mic $what still runs after '
            '${micSwapBound.inSeconds}s; the next one goes ahead');
      }).catchError((_) {});

  Future<void> _recaptureMicNow(String? deviceId, int seq) async {
    _micSwapRunning = seq;
    bool superseded() => _micSwapRunning != seq;
    // The session may have ended while this waited its turn.
    if (_localAudioStream == null) return;
    final gen = _sessionGen;
    // Capture the NEW mic first — if it fails, keep the old one working.
    final newStream = await _captureMicSwitchStream(deviceId);
    if (newStream == null) return;
    // A leave during the capture: nothing would ever stop this mic. A newer
    // re-capture that began meanwhile (the lock bound freed the lock) asked
    // for the mic the user wants now.
    if (gen != _sessionGen || _localAudioStream == null || superseded()) {
      _vcLog('[HOLLOW-VC] Mic switch: the session ended or a newer switch '
          'began during the capture, releasing the new mic');
      await _disposeReplacedMicStream(newStream);
      return;
    }
    final newTrack = newStream.getAudioTracks().first;
    newTrack.enabled = !_isMuted; // preserve mute state across the swap

    final oldStream = _localAudioStream!;
    _leavingMics.add(oldStream);
    _localAudioStream = newStream;
    _capturedAudioInputDeviceId = deviceId;

    // Re-assert the capture chain (process-global, but defensive).
    try {
      await VoiceChainNative.apply(voiceChain);
      await InputGate.reapply();
    } catch (_) {}

    await _swapAudioSendersToTrack(
        newTrack, newStream, oldStream, superseded);
    // Moves the loopback onto the new track before the old one is stopped.
    if (!superseded()) await _reconcileAloneMeter();

    _leavingMics.remove(oldStream);
    await _freeKeptMic(oldStream);

    _vcLog(superseded()
        ? '[HOLLOW-VC] Mic switch to ${deviceId ?? "default"} gave way to a '
            'newer one'
        : '[HOLLOW-VC] Mic switched live to ${deviceId ?? "default"}');
  }

  /// Captures a replacement mic stream for the live switch. Null on a
  /// getUserMedia failure or a trackless capture, so the old mic keeps going.
  Future<MediaStream?> _captureMicSwitchStream(String? deviceId) async {
    final audioConstraints = <String, dynamic>{
      'echoCancellation': true,
      // WebRTC NS off while the chain suppresses (unless fallback re-armed).
      'noiseSuppression': _wantWebrtcNs,
      'googNoiseSuppression': _wantWebrtcNs,
      // AGC stays OFF — see startAudio.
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
      _vcLog('[HOLLOW-VC] Mic switch: getUserMedia failed: $e');
      return null;
    }
    if (newStream.getAudioTracks().isEmpty) {
      await newStream.dispose();
      return null;
    }
    return newStream;
  }

  /// Mic-switch mesh pass: removeTrack + addTrack the new audio sender on
  /// every PC (NEVER replaceTrack), re-bind SFrame, renegotiate stable PCs.
  /// Once [superseded] (checked after every native step, which the newer
  /// swap's steps queue behind), the legs left belong to the newer swap.
  /// A leg that does not let go of [oldStream]'s microphone keeps it.
  Future<void> _swapAudioSendersToTrack(
      MediaStreamTrack newTrack,
      MediaStream newStream,
      MediaStream oldStream,
      bool Function() superseded) async {
    for (final entry in _peerConnections.entries.toList()) {
      if (superseded()) return;
      final peerId = entry.key;
      final pc = entry.value;
      try {
        final senders = await pc.getSenders();
        if (superseded()) return;
        for (final s in senders) {
          if (s.track?.kind == 'audio' && !_isFwdSender(peerId, s)) {
            // Judged and stopped at the next offer (mic_swap.dart).
            _sectionBook(pc).retired.add(s.senderId);
            // Still sending, it would lose its cryptor to the new one.
            if (!await pc.removeTrack(s)) {
              throw StateError('the old mic stays');
            }
            await _freeKeptMic(_keptMics.remove(peerId));
            break;
          }
        }
        if (superseded()) return;
        // Offered unsealed too: the old one is gone, and the peer must hear so.
        await _sendMicTo(peerId, pc, newTrack, newStream,
            superseded: superseded);
        if (superseded()) return;
        if (pc.signalingState == RTCSignalingState.RTCSignalingStateStable) {
          await _sendRenegotiationOffer(peerId);
        } else {
          // Offered once the leg settles.
          _pendingMicReneg.add(peerId);
        }
      } catch (e) {
        _vcLog('[HOLLOW-VC] Mic switch: sender swap failed for $peerId: $e');
        if (superseded()) return;
        await _afterFailedSwap(peerId, pc, newTrack, oldStream);
      }
    }
  }

  /// Stop + dispose the mic stream replaced by a live switch.
  Future<void> _disposeReplacedMicStream(MediaStream oldStream) async {
    try {
      for (final t in oldStream.getAudioTracks()) {
        await t.stop();
      }
      await oldStream.dispose();
    } catch (_) {}
  }

  /// Live mid-session camera device switch. NO-OP on Linux, where the V4L2
  /// device must never be closed mid-session, so the new device applies at
  /// the next camera start. Returns the new stream when a swap happened, so
  /// the provider can rebind its local preview renderer to it.
  Future<MediaStream?> setCameraDevice(String? deviceId) async {
    preferredCameraDeviceId = deviceId;
    if (CameraLane.deviceStaysOpen) return null;
    return _withCamera(() => _switchCameraDevice(deviceId));
  }

  Future<MediaStream?> _switchCameraDevice(String? deviceId) async {
    if (!_isCameraOn) return null; // next enable uses it
    if (_capturedCameraDeviceId == deviceId) return null;
    final gen = _sessionGen;
    await _camera.refresh(cameraModeFor);

    // Capture the NEW camera first — on failure keep the old one.
    final target = _camera.modeToOpen(_cameraKey(deviceId));
    final opened = await _openCamera(gen, deviceId, [target],
        refusal: CameraBlurProblem.kept);
    if (opened == null) return null;
    final newStream = opened.stream;
    final oldStream = _localVideoStream;
    _adoptCamera(opened, deviceId, asked: target);

    await _swapVideoSendersTo(newStream);

    // Release the old camera (never reached on Linux — guarded above).
    if (oldStream != null) {
      await _freeCapture(oldStream);
    }
    _vcLog('[HOLLOW-VC] Camera switched live to ${deviceId ?? "default"}');
    return newStream;
  }

  /// Camera-switch mesh pass: swap every PC's video sender to the new track
  /// (removeTrack + addTrack), re-apply VP8-first, re-bind SFrame video and
  /// renegotiate the stable PCs.
  Future<void> _swapVideoSendersTo(MediaStream newStream) async {
    for (final entry in _peerConnections.entries.toList()) {
      final peerId = entry.key;
      final pc = entry.value;
      try {
        final senders = await pc.getSenders();
        for (final s in senders) {
          if (s.track?.kind == 'video') {
            _sectionBook(pc).retired.add(s.senderId);
            await pc.removeTrack(s);
          }
        }
        if (await _sendCameraTo(peerId, pc, newStream) != true) continue;
        _cameraOnLeg(peerId, pc);
        if (pc.signalingState ==
            RTCSignalingState.RTCSignalingStateStable) {
          await _sendRenegotiationOffer(peerId);
        } else {
          _pendingCameraReneg.add(peerId);
        }
      } catch (e) {
        _vcLog(
            '[HOLLOW-VC] Camera switch: sender swap failed for $peerId: $e');
        _cameraOffLeg(peerId);
      }
    }
  }

  /// Stop + dispose a capture nothing uses any more.
  Future<void> _freeCapture(MediaStream stream) async {
    if (stream.getVideoTracks().isNotEmpty) {
      return closeCameraCapture(_blur, stream);
    }
    try {
      for (final t in stream.getTracks()) {
        await t.stop();
      }
      await stream.dispose();
    } catch (_) {}
  }

  /// Live audio output (speaker) switch. selectAudioOutput is process-global
  /// on desktop, so this applies to the session immediately.
  Future<void> setAudioOutputDevice(String? deviceId) async {
    preferredAudioOutputDeviceId = deviceId;
    if (deviceId == null) return; // system default — applies on next session
    try {
      await Helper.selectAudioOutput(deviceId);
      _vcLog('[HOLLOW-VC] Audio output switched live to $deviceId');
    } catch (e) {
      _vcLog('[HOLLOW-VC] Audio output switch failed: $e');
    }
  }

  // Renegotiation, for adding and removing video tracks

  /// Per connection: a camera or microphone between `addTrack` and its cryptor.
  final Expando<Future<void>> _sealing = Expando('sealing');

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

  /// Applies our own description [d]. One made while a sender was on its way to
  /// its cryptor may let it out, so it waits for the seal, and fails when that
  /// does not come within [bound].
  Future<void> _describe(
      String peerId, RTCPeerConnection pc, RTCSessionDescription d,
      {Duration? bound}) async {
    await _sealing[pc]?.timeout(bound ?? nativeStepBound);
    await _audioGuard(peerId, pc).setLocal(d);
  }

  Future<void> _sendRenegotiationOffer(String peerId,
      {bool iceRestart = false}) async {
    final pc = _peerConnections[peerId];
    if (pc == null || _serverId == null || _channelId == null) return;

    final seq = (_offerSeq[pc] ?? 0) + 1;
    _offerSeq[pc] = seq;
    try {
      await _offerVideoAsVp8Only(pc);
      await stopRetiredSections(
          pc, _sectionBook(pc), () => _settled(peerId, pc));
      final creating = pc.createOffer();
      final offer = await _offerStep(peerId, pc, seq, creating);
      final mungedSdp = _mungeOpusParams(offer.sdp!);
      await _offerStep(peerId, pc, seq,
          _describe(peerId, pc, RTCSessionDescription(mungedSdp, offer.type)));
      _renegOut[pc] = true;

      // `ice_restart` tells the answerer this re-offer carries no media
      // change, so it must not run its camera-track safety net, which would
      // otherwise invent a camera tile for us.
      final payload = jsonEncode(
          {'sdp': _forPeer(peerId, mungedSdp), 'ice_restart': iceRestart});
      await network_api.voiceChannelSendSignal(
        serverId: _serverId!,
        channelId: _channelId!,
        peerId: peerId,
        signalType: 'reneg_offer',
        payload: payload,
      );
      _vcLog('[HOLLOW-VC] Sent renegotiation offer to $peerId');
    } catch (e) {
      _vcLog('[HOLLOW-VC] Renegotiation offer failed for $peerId: $e');
    }
  }

  /// [step] of re-offer [seq] on [pc], bounded by [nativeStepBound]. A step
  /// past it throws, and the leg is not left as it stands: the new mic of a
  /// swap would never be negotiated, and an unsent local offer that lands
  /// late wins every glare as the lower id, so neither end offers again.
  /// When the step lands, an offer it left is rolled back and the leg offers
  /// again; one that never lands rebuilds the leg.
  Future<T> _offerStep<T>(
      String peerId, RTCPeerConnection pc, int seq, Future<T> step) async {
    try {
      return await step.timeout(nativeStepBound);
    } on TimeoutException {
      var landed = false;
      unawaited(step.then<void>((_) {}, onError: (_) {}).then((_) async {
        landed = true;
        bool current() =>
            identical(_peerConnections[peerId], pc) && _offerSeq[pc] == seq;
        if (!current()) return;
        if (pc.signalingState ==
            RTCSignalingState.RTCSignalingStateHaveLocalOffer) {
          try {
            await _audioGuard(peerId, pc)
                .setLocal(RTCSessionDescription(null, 'rollback'));
          } catch (_) {}
        }
        if (!current()) return;
        _vcLog('[HOLLOW-VC] $peerId: a late re-offer step landed, offering again');
        if (pc.signalingState == RTCSignalingState.RTCSignalingStateStable) {
          await _sendRenegotiationOffer(peerId);
        } else {
          _pendingMicReneg.add(peerId);
        }
      }));
      Timer(nativeStepBound, () {
        if (landed || !identical(_peerConnections[peerId], pc)) return;
        _vcLog('[HOLLOW-VC] $peerId: a re-offer step never answered; '
            'rebuilding the leg');
        _forcedRebuild(peerId);
      });
      rethrow;
    }
  }

  Future<void> _handleRenegOffer(
    String peerId,
    String payload,
    String serverId,
    String channelId,
  ) async {
    final pc = _peerConnections[peerId];
    if (pc == null) return;

    final v = jsonDecode(payload);
    final sdp = v['sdp'] as String? ?? '';
    if (sdp.isEmpty) return;
    if (sdpOverSectionCap(sdp)) {
      _onSdpOverCap(peerId, 'reneg_offer');
      return;
    }
    // The peer offering again is its own heal; this offer is judged afresh.
    _peerVoiceWatch.remove(peerId)?.cancel();
    final peerVoiceLost =
        _sectionBook(pc).peerSendsOnStopped(sdpSendingMids(sdp));
    // An ICE-restart re-offer changes no m-lines; running the camera safety
    // net below would materialise a renderer for the peer's INACTIVE video
    // transceiver and show a phantom camera tile.
    final iceRestart = v['ice_restart'] as bool? ?? false;

    // Glare prevention: if we also have a pending offer, lower peerId wins.
    final sigState = pc.signalingState;
    if (sigState == RTCSignalingState.RTCSignalingStateHaveLocalOffer) {
      if (localPeerId.compareTo(peerId) < 0) {
        // We win — ignore their offer, they'll process our offer.
        _vcLog('[HOLLOW-VC] Reneg glare: we win ($localPeerId < $peerId), ignoring their offer');
        if (peerVoiceLost) _watchPeerVoice(peerId);
        return;
      }
      // They win — rollback our offer.
      _vcLog('[HOLLOW-VC] Reneg glare: they win ($peerId < $localPeerId), rolling back');
      await _audioGuard(peerId, pc)
          .setLocal(RTCSessionDescription(null, 'rollback'));
      // What it offered (a new microphone) is in no description of ours now.
      _pendingMicReneg.add(peerId);
    }

    _vcLog('[HOLLOW-VC] Received renegotiation offer from $peerId');
    _noteRemoteSdp(peerId, sdp);
    final String mungedSdp;
    _applyingRemote[pc] = (_applyingRemote[pc] ?? 0) + 1;
    try {
      await _audioGuard(peerId, pc)
          .setRemote(RTCSessionDescription(sdp, 'offer'));
      _forcedRebuildRetry.remove(peerId)?.cancel();
      final answer = await pc.createAnswer();
      mungedSdp = _mungeOpusParams(answer.sdp!);
      // As long as whoever makes the sender may hold the lock: the peer waits
      // for this answer and offers nothing without it.
      await _describe(peerId, pc, RTCSessionDescription(mungedSdp, answer.type),
          bound: micSwapBound);
    } on TimeoutException {
      if (identical(_peerConnections[peerId], pc)) {
        _vcLog('[HOLLOW-VC] $peerId: no answer could be made in time, '
            'rebuilding the leg');
        _forcedRebuild(peerId);
      }
      rethrow;
    } finally {
      _applyingRemote[pc] = (_applyingRemote[pc] ?? 1) - 1;
    }
    _holdCameraRung(peerId);
    if (peerVoiceLost) _watchPeerVoice(peerId);

    final answerPayload = jsonEncode({'sdp': _forPeer(peerId, mungedSdp)});
    await network_api.voiceChannelSendSignal(
      serverId: serverId,
      channelId: channelId,
      peerId: peerId,
      signalType: 'reneg_answer',
      payload: answerPayload,
    );

    // After renegotiation, check for a remote video track we have no
    // renderer for: onTrack may not fire when a transceiver is reused. NOT
    // for an ICE restart, where nothing about the media changed and anything
    // found would be a transceiver that was already there and already idle.
    if (!iceRestart) {
      await _checkRemoteVideoTrack(peerId, pc);
    }
    if (_pendingMicReneg.remove(peerId) && identical(_peerConnections[peerId], pc)) {
      await _sendRenegotiationOffer(peerId);
    }
    _scheduleMicHeal(peerId, pc);
  }

  /// Checks for a remote video track on a PC and creates a renderer if
  /// missing, for when onTrack does not fire. Does NOT clean up renderers
  /// when video is gone: they survive camera off/on cycles so the same
  /// stream can resume receiving frames.
  Future<void> _checkRemoteVideoTrack(String peerId, RTCPeerConnection pc) async {
    try {
      if (_remoteVideoRenderers.containsKey(peerId)) return;
      final receiver = await videoReceiverInUse(pc);
      final track = receiver?.track;
      if (track == null) return;
      _vcLog('[HOLLOW-VC] Found video track without renderer for $peerId — creating');
      final stream = await createLocalMediaStream('video-$peerId');
      try {
        await stream.addTrack(track);
      } catch (_) {
        await stream.dispose();
        rethrow;
      }

      final renderer = RTCVideoRenderer();
      await renderer.initialize();
      // The leg closed meanwhile and found nothing of this to free, or the
      // track event brought its own.
      if (!identical(_peerConnections[peerId], pc) ||
          _remoteVideoRenderers.containsKey(peerId)) {
        await renderer.dispose();
        await stream.dispose();
        return;
      }
      renderer.srcObject = stream;
      _remoteVideoRenderers[peerId] = renderer;
      _remoteVideoStreams[peerId] = stream;
      _remoteVideoStreamSynthetic[peerId] = true; // always synthetic here

      await _enableSframeReceiverVideo(peerId, pc);
      await _showRemoteVideo(peerId, renderer);
    } catch (e) {
      _vcLog('[HOLLOW-VC] _checkRemoteVideoTrack error: $e');
    }
  }

  Future<void> _handleRenegAnswer(String peerId, String payload) async {
    final pc = _peerConnections[peerId];
    if (pc == null) return;

    final v = jsonDecode(payload);
    final sdp = v['sdp'] as String? ?? '';
    if (sdp.isEmpty) return;

    if (sdpOverSectionCap(sdp)) {
      _onSdpOverCap(peerId, 'reneg_answer');
      return;
    }
    // Only a connection that re-offered takes one: on a rebuilt leg's fresh
    // connection it would stand in for the initial answer, dropped as stable.
    if (_renegOut[pc] != true ||
        pc.signalingState != RTCSignalingState.RTCSignalingStateHaveLocalOffer) {
      _vcLog('[HOLLOW-VC] Ignoring a renegotiation answer from $peerId: '
          'no re-offer of ours is waiting on this leg');
      return;
    }

    _vcLog('[HOLLOW-VC] Received renegotiation answer from $peerId');
    _noteRemoteSdp(peerId, sdp);
    await _applyRemote(peerId, pc, sdp, 'answer');
    _holdCameraRung(peerId);

    await _checkPendingCameraReneg(peerId);
    _scheduleMicHeal(peerId, pc);
  }

  /// Sends the pending camera renegotiation for a peer whose PC just reached
  /// stable state.
  Future<void> _checkPendingCameraReneg(String peerId) async {
    final mic = _pendingMicReneg.remove(peerId);
    final camera = _pendingCameraReneg.contains(peerId);
    final pc = _peerConnections[peerId];
    if (pc == null) return;
    // The camera's offer carries a waiting mic too.
    if (camera && await _bringCamera(peerId, pc)) return;
    if (!mic) return;
    _vcLog('[HOLLOW-VC] Sending the pending mic renegotiation for $peerId');
    await _sendRenegotiationOffer(peerId);
  }

  /// Whether a retired section of [pc] may be judged now: the live leg,
  /// stable, no remote description being applied.
  bool _settled(String peerId, RTCPeerConnection pc) =>
      identical(_peerConnections[peerId], pc) &&
      pc.signalingState == RTCSignalingState.RTCSignalingStateStable &&
      (_applyingRemote[pc] ?? 0) == 0;

  Future<void> _applyRemote(String peerId, RTCPeerConnection pc, String sdp,
      String type) async {
    _applyingRemote[pc] = (_applyingRemote[pc] ?? 0) + 1;
    try {
      await _audioGuard(peerId, pc)
          .setRemote(RTCSessionDescription(sdp, type));
    } finally {
      _applyingRemote[pc] = (_applyingRemote[pc] ?? 1) - 1;
    }
  }

  String _overCapOf(String payload) {
    try {
      return (jsonDecode(payload) as Map)['of'] as String? ?? '?';
    } catch (_) {
      return '?';
    }
  }

  /// A description past the section cap (HOL-SEC-274), refused by the node or
  /// by [sdpOverSectionCap] and never applied. A 0.14.x peer grows a section
  /// per mic re-capture and never stops one, so the leg is rebuilt (a fresh
  /// connection has a few sections) instead of left waiting on it.
  void _onSdpOverCap(String peerId, String of) {
    _vcLog('[HOLLOW-SECURITY] $of from $peerId over the media section cap, '
        'not applied; rebuilding the leg');
    _forcedRebuild(peerId);
  }

  /// A leg rebuild the peer's input called for, spaced by [_forcedRebuilds];
  /// one held back runs once its wait is over.
  void _forcedRebuild(String peerId) {
    if (!isActive || _forcedRebuildRetry.containsKey(peerId)) return;
    // A rebuild under way would refuse this one: wait it out unspent.
    final wait = _legRebuildLeft(peerId) ?? _forcedRebuilds.admit(peerId);
    if (wait == Duration.zero) {
      unawaited(_rebuildLeg(peerId).catchError((_) {}));
      return;
    }
    _vcLog('[HOLLOW-VC] $peerId: next forced leg rebuild in ${wait.inSeconds}s');
    _forcedRebuildRetry[peerId] = Timer(wait, () {
      _forcedRebuildRetry.remove(peerId);
      if (!isActive || isChannelParticipant?.call(peerId) == false) return;
      _forcedRebuild(peerId);
    });
  }

  /// Whether a forced or camera rebuild of [peerId]'s leg is still to run.
  @visibleForTesting
  bool debugRebuildHeldBack(String peerId) =>
      _forcedRebuildRetry.containsKey(peerId) ||
      _camRebuildBeat.containsKey(peerId);

  void _watchPeerVoice(String peerId) {
    _peerVoiceWatch.remove(peerId)?.cancel();
    _peerVoiceWatch[peerId] = Timer(peerVoiceHealWait, () {
      _peerVoiceWatch.remove(peerId);
      if (!_peerConnections.containsKey(peerId)) return;
      _vcLog('[HOLLOW-VC] $peerId: its voice rode a section we stopped and it '
          'never offered again; rebuilding the leg');
      _forcedRebuild(peerId);
    });
  }

  /// Checks, behind the swap lock, that our live mic and camera still ride a
  /// live section of [pc] after a remote description; else sends them again.
  void _scheduleMicHeal(String peerId, RTCPeerConnection pc) {
    // Whoever queues behind this must not wait for a failure of it.
    unawaited(_withMic('heal', () => _healLostSection(peerId, pc, 'audio'))
        .catchError((Object e) => _vcLog('[HOLLOW-VC] Mic heal: $e')));
    if (!_isCameraOn) return;
    // Behind the camera's own lock: a change under way adds a sender too.
    unawaited(_withCamera(() => _healLostSection(peerId, pc, 'video'))
        .catchError((Object e) => _vcLog('[HOLLOW-VC] Camera heal: $e')));
  }

  /// The peer stopped the section our mic or camera rides (it judged it its
  /// own send-only one while our addTrack reused it): that track is gone from
  /// this leg although ICE stays up. It goes on a fresh sender and is offered
  /// again; past its budget the leg is rebuilt instead.
  Future<void> _healLostSection(
      String peerId, RTCPeerConnection pc, String kind) async {
    if (await _healLostTrack(peerId, pc, kind)) await _offerMic(peerId, pc);
  }

  /// One [kind] of [_healLostSection]: true when the track went back on a fresh
  /// sender and the leg must offer again.
  Future<bool> _healLostTrack(
      String peerId, RTCPeerConnection pc, String kind) async {
    final audio = kind == 'audio';
    MediaStream? sent() => audio
        ? _keptMics[peerId] ?? _localAudioStream
        : _localVideoStream;
    final stream = sent();
    if (!audio && !_isCameraOn) return false;
    // On no section because it could not be sealed: not a lost one.
    if (audio && (_micTries[peerId]?.off ?? false)) return false;
    final tracks = (audio ? stream?.getAudioTracks() : stream?.getVideoTracks()) ??
        const <MediaStreamTrack>[];
    if (stream == null || tracks.isEmpty) return false;
    if (!identical(_peerConnections[peerId], pc)) return false;
    final loss = await sectionLost(pc, tracks.first);
    bool same() =>
        identical(_peerConnections[peerId], pc) && identical(sent(), stream);
    if (loss == null || !same()) return false;
    // A camera on no section yet waits for its own renegotiation.
    if (!audio && loss.stale == null && _pendingCameraReneg.contains(peerId)) {
      return false;
    }
    if (_micHeals.admit('$peerId/$kind') != Duration.zero) {
      _forcedRebuild(peerId);
      return false;
    }
    final what = audio ? 'mic' : 'camera';
    _vcLog('[HOLLOW-VC] $peerId: our $what rode a section the peer stopped, '
        'sending it again');
    try {
      if (loss.stale != null) await pc.removeTrack(loss.stale!);
    } catch (_) {}
    try {
      return audio
          ? await _sendMicTo(peerId, pc, tracks.first, stream)
          : await _sendCameraTo(peerId, pc, stream) == true;
    } catch (e) {
      _vcLog('[HOLLOW-VC] $peerId: re-adding the $what failed: $e');
      _forcedRebuild(peerId);
      return false;
    }
  }

  /// Leak-soak census (#176, the fleet probe's `mem` op): per leg, how many
  /// transceivers and live audio senders the connection holds.
  @visibleForTesting
  Future<Map<String, Object>> debugMediaCensus() async {
    final legs = <String, Object>{};
    for (final entry in _peerConnections.entries.toList()) {
      try {
        final transceivers = await entry.value.getTransceivers();
        final senders = await entry.value.getSenders();
        // Proof the voice still flows after swaps: inbound audio bytes so far.
        var inBytes = 0;
        // Sound, not packets: a peer whose input threshold is shut still
        // sends frames, all of them silent (#160).
        var inEnergy = 0.0;
        for (final r in await entry.value.getStats()) {
          if (r.type == 'inbound-rtp' && r.values['kind'] == 'audio') {
            inBytes += (r.values['bytesReceived'] as num?)?.toInt() ?? 0;
            inEnergy +=
                (r.values['totalAudioEnergy'] as num?)?.toDouble() ?? 0;
          }
        }
        legs[entry.key] = {
          'transceivers': transceivers.length,
          'audioSenders':
              senders.where((s) => s.track?.kind == 'audio').length,
          'inAudioBytes': inBytes,
          'inAudioEnergy': inEnergy,
        };
      } catch (e) {
        legs[entry.key] = '$e';
      }
    }
    return {'legs': legs};
  }

  // Voice activity detection

  void _startVadTimer() {
    _vadTimer?.cancel();
    _vadTimer = Timer.periodic(pollInterval, (_) {
      _pollAudioLevels();
    });
  }

  /// Faster while an OBS page streams; a running poll restarts on the new beat.
  void setPollInterval(Duration interval) {
    if (interval == pollInterval) return;
    pollInterval = interval;
    if (_vadTimer != null) _startVadTimer();
  }

  void _stopVadTimer() {
    _vadTimer?.cancel();
    _vadTimer = null;
    _remoteLevels.clear();
    onLevels?.call(const {}, 0.0);
  }

  /// Hands this poll's levels on. Peers whose leg closed drop out.
  void _emitLevels() {
    if (_vadTimer == null) return;
    _remoteLevels.removeWhere((peer, _) => !_peerConnections.containsKey(peer));
    onLevels?.call(Map.of(_remoteLevels),
        _isMuted ? 0.0 : levelFromDb(_localSpeakingDetector.levelDb));
  }

  /// Our capture runs only while a connected leg carries our microphone
  /// (see [LocalMeterLoopback]); alone, the loopback carries it instead so
  /// the self ring and the stream overlay keep reading our voice. Desktop
  /// only: phones keep their audio session untouched. Muted = mic off: a
  /// muted user alone in a room is not recorded (Vitalik, 2026-10-15).
  final AloneMeterKeeper<MediaStream, Object> _aloneMeter;

  static AloneMeterKeeper<MediaStream, LocalMeterLoopback> _newAloneMeter() =>
      AloneMeterKeeper<MediaStream, LocalMeterLoopback>(
        start: (stream) =>
            LocalMeterLoopback.open(stream.getAudioTracks().first, stream,
                log: _vcLog),
        stop: (loop) => loop.close(),
        log: _vcLog,
      );

  static final bool _meterLoopbackPlatform =
      Platform.isWindows || Platform.isMacOS || Platform.isLinux;

  /// A leg that reached connected keeps its send stream through a held
  /// `disconnected`, so it still carries our capture.
  bool _legCarriesCapture(RTCPeerConnection pc) {
    final s = pc.connectionState;
    return s == RTCPeerConnectionState.RTCPeerConnectionStateConnected ||
        s == RTCPeerConnectionState.RTCPeerConnectionStateDisconnected;
  }

  bool _aloneMeterOff = true;

  Future<void> _reconcileAloneMeter() {
    if (!_meterLoopbackPlatform) return Future.value();
    final stream = _localAudioStream;
    final hasTrack = stream != null && stream.getAudioTracks().isNotEmpty;
    return _aloneMeter.update(
      source: !_aloneMeterOff && !_isMuted && hasTrack ? stream : null,
      alone: !_peerConnections.values.any(_legCarriesCapture),
    );
  }

  /// A poll in flight: a beat that lands meanwhile is skipped, never queued
  /// (getStats on a busy mesh can outlast the beat, and stacked polls pile up).
  bool _pollInFlight = false;

  @visibleForTesting
  Future<void> debugPollAudioLevels() => _pollAudioLevels();

  Future<void> _pollAudioLevels() async {
    if (_pollInFlight) return;
    _pollInFlight = true;
    try {
      // Bounded: a getStats that never answers must not freeze speaking state.
      await _pollAudioLevelsOnce()
          .timeout(const Duration(seconds: 3), onTimeout: () {});
    } finally {
      _pollInFlight = false;
    }
  }

  Future<void> _pollAudioLevelsOnce() async {
    final newSpeaking = <String>{};

    // LOCAL: the native capture meter, one process-global read; alone in
    // the channel the meter loopback keeps the capture running (see
    // [_aloneMeter]). See [LocalSpeakingDetector] for why not getStats.
    //
    // Reported as its OWN flag rather than as our peer id inside the set,
    // mirroring the 1:1 path: the set is keyed by ROUTABLE device ids and
    // the UI often holds the MASTER id, so a membership test for ourselves
    // silently missed and the self indicator never lit.
    var newLocal = await _localSpeakingDetector.poll(muted: _isMuted);

    // REMOTE: one getStats pass per peer connection. Where the plugin has no
    // capture meter, the same pass also carries the old outgoing-level
    // guess.
    var wantLocal = !_isMuted && !_localSpeakingDetector.hasMeter;

    // A snapshot: each leg's stats are awaited, and a member can leave meanwhile.
    for (final entry in _peerConnections.entries.toList()) {
      if (!identical(_peerConnections[entry.key], entry.value)) continue;
      final levels = await _checkAudioLevels(entry.value, entry.key,
          wantLocal: wantLocal);
      if (levels.remote) newSpeaking.add(entry.key);
      if (levels.localReported) {
        wantLocal = false;
        if (levels.local) newLocal = true;
      }
    }

    if (newLocal != _localSpeaking ||
        !_setEquals(newSpeaking, _speakingPeers)) {
      _localSpeaking = newLocal;
      _speakingPeers
        ..clear()
        ..addAll(newSpeaking);
      onSpeakingChanged?.call(Set.of(_speakingPeers), _localSpeaking);
    }
    _emitLevels();
  }

  /// One-shot diagnostic, twin of the one in `voice_service.dart`. Logged
  /// once per session so a single test run settles whether this platform's
  /// getStats carries an outgoing audio level at all.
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
    _vcLog('[HOLLOW-VAD-DIAG] '
        '${lines.isEmpty ? "no audio reports" : lines.join(" | ")}');
  }

  /// One getStats pass over [pc]: that peer's inbound audio, plus, when
  /// [wantLocal], our own outgoing level from the same report set.
  ///
  /// Local detection deliberately rides the peer connection instead of a
  /// second mic handle: the old `record` path shells out to `parecord` on
  /// Linux, which PipeWire systems lack, so every Linux user's OWN indicator
  /// stayed dark (issue #37). It also puts voice channels on the same
  /// detector and threshold as 1:1 calls, which previously disagreed because
  /// `record` reports PEAK dBFS pre-processing and getStats RMS post.
  ///
  /// [localReported] distinguishes "this PC says we are silent" from "this
  /// PC carried no outgoing audio report at all": only the former ends the
  /// search, so a receive-only PC falls through instead of pinning us silent.
  Future<({bool remote, bool local, bool localReported})> _checkAudioLevels(
    RTCPeerConnection pc,
    String peerId, {
    required bool wantLocal,
  }) async {
    var remote = false;
    var local = false;
    var localReported = false;
    try {
      final stats = await pc.getStats();
      _logVadStatsOnce(stats);
      final fwdIn = _fwdIn[peerId] ?? const {};
      final fwdOut = _fwdOut[peerId] ?? const {};
      final fwdSources = {
        for (final r in stats)
          if (r.type == 'media-source' &&
              fwdOut.containsKey(r.values['trackIdentifier']))
            r.id,
      };
      for (final report in stats) {
        if (report.values['kind'] != 'audio') continue;
        if (fwdIn.containsKey(report.values['trackIdentifier']) ||
            fwdSources.contains(report.id) ||
            fwdSources.contains(report.values['mediaSourceId'])) {
          continue;
        }
        switch (report.type) {
          case 'inbound-rtp':
            remote = _detectSpeech(report.values, 'in-$peerId');
            _remoteLevels[peerId] =
                levelFromAudioLevel(report.values['audioLevel'] as num?);
            // Local: media-source carries audioLevel on Android,
            // outbound-rtp on desktop. Take either, keeping SEPARATE energy
            // keys so one's totalAudioEnergy fallback cannot consume the
            // other's delta within a single poll.
          case 'media-source':
            if (wantLocal) {
              local |= _detectSpeech(report.values, 'out-src');
              localReported = true;
            }
          case 'outbound-rtp':
            if (wantLocal) {
              local |= _detectSpeech(report.values, 'out-rtp');
              localReported = true;
            }
        }
      }
    } catch (_) {}
    return (remote: remote, local: local, localReported: localReported);
  }

  /// Detects speech from an RTP stats report, by totalAudioEnergy delta or
  /// direct audioLevel.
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

  bool _setEquals(Set<String> a, Set<String> b) {
    if (a.length != b.length) return false;
    return a.containsAll(b);
  }

  /// A fresh connection to [peerId], replacing the leg we held. Null when the
  /// room was left, or the peer left it, while it was being made.
  Future<RTCPeerConnection?> _createPeerConnection(String peerId) async {
    final gen = _sessionGen, left = _departures[peerId];
    bool unwanted() => gen != _sessionGen || left != _departures[peerId];
    await closePeer(peerId);

    var epoch = _legEpoch;
    var config = iceConfigFor?.call(peerId) ?? iceServers;
    _noteLegPolicy(peerId, config);
    var pc = await pcFactory(config);
    // Who we trust moved while it was built: nothing has used it yet.
    for (var tries = 0; epoch != _legEpoch && tries < 3; tries++) {
      _vcLog('[HOLLOW-VC] $peerId: leg policy moved while building, '
          'building it again');
      await _discardConnection(pc);
      epoch = _legEpoch;
      config = iceConfigFor?.call(peerId) ?? iceServers;
      _noteLegPolicy(peerId, config);
      pc = await pcFactory(config);
    }
    if (unwanted()) {
      _vcLog('[HOLLOW-VC] $peerId: left while its leg was built, dropping it');
      await _discardConnection(pc);
      return null;
    }
    _peerConnections[peerId] = pc;
    // Never resets the held candidates: what the peer trickled since closePeer
    // began is this leg's (signals are not awaited one by one), and the flush
    // judges each against the session it lands in.
    _remoteDescSet[peerId] = false;

    pc.onIceCandidate = (candidate) => _audioGuard(peerId, pc)
        .candidate(() => _onLocalIceCandidate(peerId, candidate));
    pc.onConnectionState = (state) =>
        _onPeerConnectionState(peerId, pc, state);
    // Remote audio plays automatically via the libwebrtc default sink; in
    // gossip mode received tracks are also forwarded to other neighbors.
    pc.onTrack = (RTCTrackEvent event) => _audioGuard(peerId, pc)
        .track(() => _onPeerTrack(peerId, pc, event));

    return pc;
  }

  /// Closes a connection that never became a leg.
  Future<void> _discardConnection(RTCPeerConnection pc) async {
    try {
      await pc.close();
    } catch (_) {}
    try {
      await pc.dispose();
    } catch (_) {}
  }

  void _noteLegPolicy(String peerId, Map<String, dynamic> config) {
    if (isRelayOnlyConfig(config)) {
      _relayOnlyLegs.add(peerId);
    } else {
      _relayOnlyLegs.remove(peerId);
    }
  }

  /// Rebuilds relay-only each leg built direct to a peer the verdict now
  /// relays (HOL-SEC-237), and returns their peers: its checks would keep
  /// reaching our host sockets. Never the reverse: a leg the verdict loosened
  /// stays relayed until its next rebuild. The dialing side redials; the other
  /// drops its leg now and asks for one.
  Future<List<String>> rejudgeLegs() async {
    _legEpoch++;
    final tightened = <String>[];
    for (final peerId in _peerConnections.keys.toList()) {
      if (_relayOnlyLegs.contains(peerId)) continue;
      if (!isRelayOnlyConfig(iceConfigFor?.call(peerId) ?? iceServers)) {
        continue;
      }
      tightened.add(peerId);
      _vcLog('[HOLLOW-VC] $peerId: leg policy moved to relay-only, rebuilding');
      _legRebuiltAt[peerId] = DateTime.now();
      if (shouldInitiateIceRepair(localPeerId, peerId)) {
        await _redialLeg(peerId);
      } else {
        await closePeer(peerId);
        onLinkHealth?.call(peerId,
            const LinkHealthSnapshot(health: LinkHealth.reconnecting));
        await _sendLegRestart(peerId);
      }
    }
    return tightened;
  }

  /// onIceCandidate handler: relays each locally gathered candidate to the
  /// peer over the MLS-encrypted signal channel.
  void _onLocalIceCandidate(String peerId, RTCIceCandidate candidate) {
    if (candidate.candidate == null || candidate.candidate!.isEmpty) return;
    if (_serverId == null || _channelId == null) return;
    final leaving = candidateForLeg(candidate.candidate!,
        relayOnly: _relayOnlyLegs.contains(peerId));
    if (leaving == null) return;

    final payload = jsonEncode({
      'candidate': leaving,
      'sdpMid': candidate.sdpMid,
      'sdpMLineIndex': candidate.sdpMLineIndex,
    });
      // .catchError, not try/catch: a sync try/catch around the un-awaited
      // Future catches nothing. Safe to swallow, since candidates are
      // best-effort and the connection renegotiates without this one.
    network_api.voiceChannelSendSignal(
      serverId: _serverId!,
      channelId: _channelId!,
      peerId: peerId,
      signalType: 'ice',
      payload: payload,
    ).catchError((_) {});
  }

  /// onConnectionState handler: fires onPeerConnected plus a delayed
  /// ICE-route log on connect, and tears the PC down on failed or closed.
  void _onPeerConnectionState(
      String peerId, RTCPeerConnection pc, RTCPeerConnectionState state) {
    _vcLog('[HOLLOW-VC] Connection state with $peerId: $state');
    unawaited(_reconcileAloneMeter());
    if (state == RTCPeerConnectionState.RTCPeerConnectionStateConnected) {
      onPeerConnected?.call(peerId);
      _logIceRoute(peerId, pc);
      scheduleIceRepair(peerId);
      // Clear the flair explicitly: a leg we had given up on is republished
      // as `lost`, and the FRESH watchdog that replaces it starts out
      // believing it already published "healthy", so it would never say so.
      _showHealth(peerId, const LinkHealthSnapshot());
      _startLinkWatch(peerId);
      // The leg is back: stop reaching for it, and put back the receive-side
      // state the fresh receiver does not carry (deafen, per-peer volume).
      _legRedial.remove(peerId)?.cancel();
      unawaited(_restorePeerAudioState(peerId));
      unawaited(_forwardGossipSources());
      // Asked again: a want that beat the far side's leg was dropped there.
      _wantSent.remove(peerId);
      _scheduleWants();
    }
    // Our own teardown reports `closed` right back here; that is not the
    // remote end going away.
    if (_closingPeers.contains(peerId)) return;

    final watch = _linkWatch[peerId];
    if (watch != null) {
      // The leg has been up before, so trouble now earns the hold-open
      // ladder: hold it, restart ICE, close only once the window is spent.
      watch.noteTransportState(state);
      return;
    }
    // Never connected: a setup failure for this leg, which the mesh's own
    // join machinery retries. A `failed` waits out the setup grace first.
    if (state == RTCPeerConnectionState.RTCPeerConnectionStateClosed) {
      closePeer(peerId);
      return;
    }
    _noteSetupState(peerId, pc, state);
  }

  /// Feeds a never-connected leg's state to its setup grace, which closes the
  /// leg if it is still failed when the grace ends. Closing or connecting the
  /// leg cancels it.
  void _noteSetupState(
      String peerId, RTCPeerConnection pc, RTCPeerConnectionState state) {
    if (!identical(_peerConnections[peerId], pc)) return;
    var held = _setupFailure[peerId];
    if (held != null && !identical(held.pc, pc)) {
      held.grace.cancel();
      held = null;
    }
    if (held == null) {
      if (state != RTCPeerConnectionState.RTCPeerConnectionStateFailed) return;
      held = (
        pc: pc,
        grace: SetupFailureGrace(
          grace: setupFailureGrace,
          onExpired: () {
            _setupFailure.remove(peerId);
            _vcLog('[HOLLOW-VC] $peerId: still failed after the setup grace, '
                'closing the leg');
            closePeer(peerId);
          },
        ),
      );
      _setupFailure[peerId] = held;
      _vcLog('[HOLLOW-VC] $peerId: failed before connect, holding '
          '${setupFailureGrace.inSeconds}s for a late candidate');
    }
    held.grace.note(state);
  }

  /// Begin holding [peerId]'s leg open across network trouble. Idempotent:
  /// a leg that reconnects keeps the watchdog it already had.
  void _startLinkWatch(String peerId) {
    _setupFailure.remove(peerId)?.grace.cancel();
    if (_linkWatch.containsKey(peerId)) return;
    _linkWatch[peerId] = LinkWatchdog(
      label: 'VC-LINK',
      log: _vcLog,
      peerConnection: () => _peerConnections[peerId],
      isPolite: shouldInitiateIceRepair(localPeerId, peerId),
      ladder: cameraLadderNow,
      onCameraReading: (reading) =>
          unawaited(_noteCameraReading(peerId, reading).catchError((_) {})),
      onHealth: (snapshot) => _showHealth(peerId, snapshot),
      onRoute: (route) => onLinkRoute?.call(peerId, route),
      onDelay: (delay) => onLinkDelay?.call(peerId, delay),
      onRecoverLink: () => _rebuildLeg(peerId),
      onApplyRung: (rung) => applyVideoRungFor(peerId, rung),
      canSignal: canSignal,
      onGiveUp: () {
        _vcLog('[HOLLOW-VC] $peerId: hold-open window spent, closing the leg');
        onLegGiveUp?.call(peerId);
        unawaited(closePeer(peerId).then((_) {
          // `closePeer` stops the watchdog, and a stopped watchdog publishes
          // a HEALTHY snapshot, which would wipe the flair off a member we
          // can no longer hear. Keep saying what is true until the leg is
          // actually back.
          onLinkHealth?.call(
              peerId, const LinkHealthSnapshot(health: LinkHealth.lost));
        }));
        // Not the end of the story the way a DM hangup is: this member is
        // still sitting in the channel, so keep trying to reach them.
        _scheduleLegRedial(peerId);
      },
    )..start();
  }

  /// Rebuilds the media leg to [peerId] without leaving the channel.
  ///
  /// Drop the leg and bring it up from scratch, exactly as a member joining
  /// does: `_createPeerConnection` closes any existing PC first, so the fresh
  /// offer rebuilds BOTH ends and both get new SFrame cryptors in the
  /// known-good order rather than repaired in place.
  ///
  /// The mesh gives the offer to the lexicographically LOWER id, which left
  /// the higher side with no recovery at all: it closed its leg and waited
  /// for an offer nobody was going to send. It asks now, with
  /// [_sendLegRestart].
  Future<void> _rebuildLeg(String peerId) async {
    if (_serverId == null || _channelId == null) return;
    if (_legRebuiltRecently(peerId)) {
      _vcLog('[HOLLOW-VC] $peerId: a leg rebuild is already under way — '
          'standing down rather than crossing it');
      return;
    }
    _legRebuiltAt[peerId] = DateTime.now();
    if (shouldInitiateIceRepair(localPeerId, peerId)) {
      await _redialLeg(peerId);
      return;
    }
    _vcLog('[HOLLOW-VC] $peerId: asking them to rebuild the leg (they dial)');
    await _sendLegRestart(peerId);
  }

  /// Whether a rebuild of this leg began recently enough to still own it.
  bool _legRebuiltRecently(String peerId) => _legRebuildLeft(peerId) != null;

  /// How long the rebuild of this leg under way still owns it, or null.
  Duration? _legRebuildLeft(String peerId) {
    final at = _legRebuiltAt[peerId];
    if (at == null) return null;
    final left = legRebuildWindow - DateTime.now().difference(at);
    return left > Duration.zero ? left : null;
  }

  /// Tears the leg down and offers a fresh one. Only ever called on the
  /// DIALING side: two crossing rebuilds would ping-pong closing each other's
  /// fresh peer connection, since `_createPeerConnection` closes what it finds.
  Future<void> _redialLeg(String peerId) async {
    _vcLog('[HOLLOW-VC] $peerId: rebuilding the leg (we dial)');
    await closePeer(peerId);
    // `closePeer` stops the watchdog, and a stopped watchdog publishes
    // HEALTHY, so without this the flair blinks off for the whole rebuild,
    // exactly when the member is least able to hear us.
    onLinkHealth?.call(
        peerId, const LinkHealthSnapshot(health: LinkHealth.reconnecting));
    if (_serverId == null || _channelId == null) return;
    if (_connecting.contains(peerId)) return;
    try {
      await _dial(peerId);
    } catch (e) {
      _vcLog('[HOLLOW-VC] $peerId: leg rebuild dial failed: $e');
      onLinkHealth?.call(
          peerId, const LinkHealthSnapshot(health: LinkHealth.lost));
    }
  }

  /// Ask [peerId] to re-offer the leg between us.
  Future<void> _sendLegRestart(String peerId) async {
    if (_serverId == null || _channelId == null) return;
    try {
      await network_api.voiceChannelSendSignal(
        serverId: _serverId!,
        channelId: _channelId!,
        peerId: peerId,
        signalType: 'leg_restart',
        payload: '{}',
      );
    } catch (e) {
      _vcLog('[HOLLOW-VC] leg_restart to $peerId failed: $e');
    }
  }

  /// [peerId] cannot dial us (we hold the lower id) and is asking for a fresh
  /// leg.
  Future<void> _handleLegRestart(String peerId) async {
    if (!shouldInitiateIceRepair(localPeerId, peerId)) {
      // Only the dialing side may act on this. Honouring it here would mint
      // a second dialer and put us straight back into the glare this avoids.
      _vcLog('[HOLLOW-VC] Ignoring leg_restart from $peerId — they are the '
          'dialing side, not us');
      return;
    }
    if (_legRebuiltRecently(peerId)) {
      _vcLog('[HOLLOW-VC] $peerId asked for a leg rebuild, but one is already '
          'under way — standing down');
      return;
    }
    _legRebuiltAt[peerId] = DateTime.now();
    _vcLog('[HOLLOW-VC] $peerId asked us to rebuild the leg');
    await _redialLeg(peerId);
  }

  /// Keeps reaching for a leg whose hold-open window was spent.
  ///
  /// Slow on purpose: a leg only reaches here after the ladder held it for
  /// the full window, so the network is properly down rather than wobbling.
  /// Stops on its own once the leg comes back or the member leaves.
  void _scheduleLegRedial(String peerId, {int attempt = 1}) {
    _legRedial.remove(peerId)?.cancel();
    final seconds = (10 * attempt).clamp(10, 60);
    _legRedial[peerId] = Timer(Duration(seconds: seconds), () async {
      _legRedial.remove(peerId);
      if (!isActive) return;
      if (isChannelParticipant?.call(peerId) == false) {
        _vcLog('[HOLLOW-VC] $peerId left the channel — giving up the re-dial');
        return;
      }
      // A live watchdog means the leg connected again and is being held open
      // by the ladder; this retry has nothing left to do.
      if (_linkWatch.containsKey(peerId)) return;
      if (canSignal?.call() == false) {
        // Our own relay link is down, so the offer would be dropped before
        // it left the machine. Wait rather than spend an attempt on nothing.
        _scheduleLegRedial(peerId, attempt: attempt);
        return;
      }
      _vcLog('[HOLLOW-VC] $peerId: reaching for the leg again '
          '(attempt $attempt)');
      _legRebuiltAt.remove(peerId);
      await _rebuildLeg(peerId);
      _scheduleLegRedial(peerId, attempt: attempt + 1);
    });
  }

  /// A voice that did not take its volume with its description takes it once
  /// the leg is up, or a moment later. Mute rides the shared local track and
  /// survives a rebuild untouched.
  Future<void> _restorePeerAudioState(String peerId) async {
    if (await _refreshVolume(peerId, 'connected')) return;
    await Future<void>.delayed(const Duration(milliseconds: 800));
    await _refreshVolume(peerId, 'connected, again');
  }

  /// Holds the camera we send to ONE peer to [rung].
  ///
  /// Per peer, because in a mesh each leg has its own sender and its own
  /// uplink problem: one member on a bad connection gets a smaller picture
  /// of us and nobody else pays for it.
  Future<bool> applyVideoRungFor(String peerId, VideoRung rung) async {
    final pc = _peerConnections[peerId];
    if (pc == null) return false;
    if (_cameraLegs.contains(peerId)) _cameraRungs[peerId] = rung;
    try {
      final senders = await pc.getSenders();
      // A newer rung asked for meanwhile is the one to hold.
      rung = _cameraRungs[peerId] ?? rung;
      for (final sender in senders) {
        if (sender.track?.kind != 'video') continue;
        final params = sender.parameters;
        final encodings = params.encodings;
        if (encodings == null || encodings.isEmpty) return false;
        for (final e in encodings) {
          e.active = !rung.isPaused;
          e.maxBitrate = rung.isPaused ? null : rung.maxBitrateBps;
          e.maxFramerate = rung.maxFramerate;
          e.scaleResolutionDownBy = rung.scaleDownBy;
        }
        params.degradationPreference =
            RTCDegradationPreference.MAINTAIN_RESOLUTION;
        final ok = await sender.setParameters(params);
        _vcLog('[HOLLOW-VC] $peerId video rung "${rung.label}" accepted=$ok');
        return ok;
      }
    } catch (e) {
      _vcLog('[HOLLOW-VC] applyVideoRungFor($peerId) failed: $e');
    }
    return false;
  }

  /// Logs which ICE route the succeeded candidate pair took. Diagnostics
  /// only.
  Future<void> _logIceRoute(String peerId, RTCPeerConnection pc) async {
    final route = await probeIceRoute(() => pc);
    _vcLog(route == null
        ? '[HOLLOW-VC] ICE route to $peerId: no succeeded candidate pair found'
        : '[HOLLOW-VC] ICE route to $peerId: $route');
  }

  /// Peers whose one-shot ICE repair has already been spent this session.
  final Set<String> _iceRepairDone = {};

  /// Peers with a renegotiation we started in flight. Glare is normally
  /// arbitrated inline by signalingState plus the peer-id tiebreak, but an
  /// ICE restart is a NEW renegotiation source, so it gets an explicit busy
  /// flag rather than leaning on that tiebreak.
  final Set<String> _renegInFlight = {};

  /// Whether "Always relay calls" is on, injected so the service never
  /// reaches into Riverpod. Forced-relay users must NEVER be repaired to
  /// direct: that routing is a deliberate privacy choice.
  bool Function()? isForcedRelay;

  /// One-shot "direct whenever direct is possible" repair for a mesh PC; see
  /// `ice_repair.dart` for why the nomination race makes it necessary and why
  /// exactly one attempt is the right budget.
  ///
  /// The highest-value lane for it: a VC audio PC repaired to direct is also
  /// what flips the screen-share `route` hint to `direct`, which lets the
  /// sharer promote this viewer onto a peer branch.
  void scheduleIceRepair(String peerId, {int attempt = 0}) {
    if (_iceRepairDone.contains(peerId)) return;
    if (isForcedRelay?.call() ?? false) return;
    if (_relayOnlyLegs.contains(peerId)) return;
    if (!shouldInitiateIceRepair(localPeerId, peerId)) {
      _iceRepairDone.add(peerId); // the other side owns the attempt
      return;
    }
    Future<void>.delayed(
      attempt == 0 ? const Duration(seconds: 10) : const Duration(seconds: 5),
      () async {
        if (_iceRepairDone.contains(peerId)) return;
        final pc = _peerConnections[peerId];
        if (pc == null) return;

        // Quiescent window only (see the DM-lane twin): no renegotiation of
        // ours in flight, and the PC settled in `stable`.
        final busy = _renegInFlight.contains(peerId) ||
            _pendingCameraReneg.contains(peerId) ||
            pc.signalingState != RTCSignalingState.RTCSignalingStateStable;
        if (busy) {
          if (attempt < 5) {
            scheduleIceRepair(peerId, attempt: attempt + 1);
          } else {
            _vcLog('[HOLLOW-ICE-REPAIR] $peerId: no quiet window — '
                'accepting the relayed pair');
            _iceRepairDone.add(peerId);
          }
          return;
        }

        final verdict = await assessIceRepair(pc);
        if (verdict == null) return;
        if (!verdict.shouldRepair) {
          _iceRepairDone.add(peerId);
          return;
        }

        _iceRepairDone.add(peerId); // one attempt, whatever happens
        _vcLog('[HOLLOW-ICE-REPAIR] $peerId: relayed pair with direct '
            'candidates both sides (${verdict.detail}) — restarting ICE');
        if (!await restartIceOn(pc)) return;
        _renegInFlight.add(peerId);
        try {
          await _sendRenegotiationOffer(peerId, iceRestart: true);
        } finally {
          _renegInFlight.remove(peerId);
        }

        final after = await probeIceRoute(() => _peerConnections[peerId]);
        _vcLog(after == null
            ? '[HOLLOW-ICE-REPAIR] $peerId: post-restart route unknown'
            : after.isDirect
                ? '[HOLLOW-ICE-REPAIR] $peerId: repaired to direct: $after'
                : '[HOLLOW-ICE-REPAIR] $peerId: still relayed: $after');
        onIceRouteRepaired?.call(peerId, after?.isDirect ?? false);
      },
    );
  }

  /// Fired after a repair attempt settles (direct = true when it worked) so
  /// the provider can refresh anything keyed on the route, notably the
  /// screen-watch hint.
  void Function(String peerId, bool direct)? onIceRouteRepaired;

  /// onTrack handler: bind SFrame receivers for the new audio/video track,
  /// then (gossip mode only) forward received audio to other neighbors.
  void _onPeerTrack(String peerId, RTCPeerConnection pc, RTCTrackEvent event) {
    final fwdOrigin = event.track.kind == 'audio' && event.streams.isNotEmpty
        ? forwardOriginOfStream(event.streams.first.id)
        : null;
    if (fwdOrigin != null && _acceptsForward(peerId, fwdOrigin)) {
      unawaited(_receiveForwarded(peerId, fwdOrigin, event));
      return;
    }
    if (event.track.kind == 'audio') {
      // REBIND, not just enable: a remote mid-call mic switch lands as a NEW
      // transceiver, and _enableSframeReceiver is idempotent per
      // (peer, kind), so it would silently keep the cryptor on the dead
      // receiver and the fresh track would play as ciphertext.
      unawaited(_rebindSframeReceiver(peerId, pc, event.receiver));
      _redirectNewVoice(peerId, event.receiver);
    } else if (event.track.kind == 'video') {
      _handleRemoteVideoTrack(peerId, event, pc);
    }

    _forwardGossipAudio(peerId, event);
  }

  /// Gossip: a voice heard straight from its speaker, kept so it can go on to
  /// a leg that asks for it, one hop only.
  void _forwardGossipAudio(String peerId, RTCTrackEvent event) {
    if (event.track.kind != 'audio' || event.streams.isEmpty) return;
    _gossipSources[peerId] = (event.track, event.streams.first);
    unawaited(_forwardGossipSources());
  }

  /// Puts on each leg exactly the voices it asked for and we hear straight,
  /// each sender under its own SFrame cryptor BEFORE the renegotiation that
  /// carries it: with no key yet nothing is forwarded, and [setSframeKey]
  /// runs this again.
  Future<void> _forwardGossipSources() =>
      _fwdSync = _fwdSync.then((_) => _syncForwards()).catchError((_) {});

  Future<void> _syncForwards() async {
    final fc = frameCryptor;
    // A want proves the asker is in gossip, whatever this side was last told.
    final keyed = gossipForwardingEnabled && fc != null && fc.isEnabled;
    for (final leg in _peerConnections.keys.toList()) {
      final pc = _peerConnections[leg];
      if (pc == null) continue;
      final want = keyed
          ? forwardsFor(
              leg: leg,
              self: localPeerId,
              wanted: _fwdWanted[leg] ?? const {},
              heard: _gossipSources.keys.toSet())
          : const <String>{};
      final out = _fwdOut[leg] ??= {};
      final asked = _fwdWanted[leg] ?? const <String>{};
      if (asked.isNotEmpty &&
          !_setEquals(want, {for (final v in out.values) v.origin})) {
        _vcLog('[HOLLOW-VC] Gossip: want from $leg: asked=$asked '
            'heard=${_gossipSources.keys.toSet()} forwards=$want keyed=$keyed');
      }
      var changed = false;
      for (final e in out.entries.toList()) {
        final origin = e.value.origin;
        if (want.contains(origin) && _gossipSources[origin]?.$1.id == e.key) {
          continue;
        }
        out.remove(e.key);
        changed = true;
        // Stopped at the forward renegotiation, like a retired mic.
        _sectionBook(pc).retired.add(e.value.sender.senderId);
        try {
          await pc.removeTrack(e.value.sender);
        } catch (_) {}
        if (!out.values.any((v) => v.origin == origin)) {
          await fc?.disableKind(leg, forwardCryptorKind(origin));
        }
      }
      for (final origin in want) {
        final (track, stream) = _gossipSources[origin]!;
        final trackId = track.id;
        if (trackId == null || out.containsKey(trackId)) continue;
        RTCRtpSender? sender;
        try {
          sender = await pc.addTrack(track, stream);
          final kind = forwardCryptorKind(origin);
          await fc!.rebindSender(leg, sender, kind: kind, fresh: true);
          if (!fc.encrypts(leg, sender, kind: kind)) {
            throw StateError('no SFrame cryptor bound');
          }
          out[trackId] = (origin: origin, sender: sender);
          changed = true;
          _vcLog('[HOLLOW-VC] Gossip: forwarding $origin to $leg under SFrame');
        } catch (e) {
          if (sender != null) {
            try {
              await pc.removeTrack(sender);
            } catch (_) {}
          }
          _vcLog('[HOLLOW-VC] Gossip: forward of $origin to $leg failed: $e');
        }
      }
      if (changed) _fwdReneg.touch(leg);
    }
  }

  /// Binds a decryptor to each voice [peerId] forwards to us, for a key that
  /// landed after the track did; [fresh] re-creates a binding that may be wedged.
  Future<void> _bindForwardedReceivers(String peerId, RTCPeerConnection pc,
      {bool fresh = false}) async {
    final fc = frameCryptor;
    final forwarded = _fwdIn[peerId];
    if (fc == null || !fc.isEnabled || forwarded == null || forwarded.isEmpty) {
      return;
    }
    try {
      for (final r in await pc.getReceivers()) {
        final origin = forwarded[r.track?.id];
        if (origin == null) continue;
        final kind = forwardCryptorKind(origin);
        if (fresh) await fc.disableReceiver(peerId, kind: kind);
        await fc.rebindReceiver(peerId, r, kind: kind);
      }
    } catch (e) {
      _vcLog('[HOLLOW-VC] Gossip: forwarded decryptor bind failed for $peerId: $e');
    }
  }

  /// One renegotiation carries a burst of forward changes to [peerId].
  Future<void> _renegotiateForwards(String peerId) async {
    final pc = _peerConnections[peerId];
    if (pc == null) return;
    if (pc.signalingState != RTCSignalingState.RTCSignalingStateStable) {
      _fwdReneg.touch(peerId);
      return;
    }
    _vcLog('[HOLLOW-VC] Gossip: renegotiating $peerId for its forwards');
    // A forward changes no camera, so the far side's camera net must not run.
    await _sendRenegotiationOffer(peerId, iceRestart: true);
  }

  /// [peerId] asked us for the voices it hears from no leg of its own.
  void _onForwardWant(String peerId, String payload) {
    if (!_peerConnections.containsKey(peerId)) return;
    final origins = <String>{};
    try {
      final list = (jsonDecode(payload) as Map)['origins'];
      if (list is List) origins.addAll(list.whereType<String>());
    } catch (_) {
      return;
    }
    _fwdWanted[peerId] = origins;
    _vcLog('[HOLLOW-VC] Gossip: $peerId asks for ${origins.length} forwarded voices');
    unawaited(_forwardGossipSources());
  }

  void _scheduleWants() {
    _wantsTimer?.cancel();
    _wantsTimer = Timer(const Duration(milliseconds: 400), _sendWants);
  }

  /// Tells each leg whom we hear from no leg at all, when that changed.
  void _sendWants() {
    final sid = _serverId, cid = _channelId;
    if (sid == null || cid == null) return;
    final members = channelMembers?.call() ?? const <String>{};
    final settling = _awaitNeighbourLegs(members);
    if (!gossipForwardingEnabled) return;
    final want = forwardWants(
      gossip: gossipMode,
      self: localPeerId,
      members: members,
      live: _linkWatch.keys.toSet(),
      settling: settling,
    );
    for (final leg in _peerConnections.keys) {
      if (_setEquals(_wantSent[leg] ?? const {}, want)) continue;
      _wantSent[leg] = want;
      network_api
          .voiceChannelSendSignal(
            serverId: sid,
            channelId: cid,
            peerId: leg,
            signalType: 'fwd_want',
            payload: jsonEncode({'origins': want.toList()..sort()}),
          )
          .catchError((_) {});
    }
  }

  /// The neighbours whose leg is still inside its setup grace. A leg past it
  /// never formed (an offer can land before the far side's voice channel
  /// exists, and nothing else retries a leg that never connected), so we reach
  /// for it again, more slowly each time, until it comes up.
  Set<String> _awaitNeighbourLegs(Set<String> members) {
    final expected = gossipMode
        ? {
            for (final n in gossipNeighbors)
              if (n != localPeerId && members.contains(n)) n,
          }
        : const <String>{};
    _legAwaited.removeWhere(
        (p, _) => !expected.contains(p) || _linkWatch.containsKey(p));
    final now = DateTime.now();
    final settling = <String>{};
    DateTime? next;
    for (final p in expected) {
      if (_linkWatch.containsKey(p)) continue;
      var w = _legAwaited[p] ??=
          (since: now, reachAt: now.add(legSetupGrace), reaches: 0);
      if (!now.isBefore(w.reachAt)) {
        final reaches = w.reaches + 1;
        final backoff = Duration(
            milliseconds:
                (legSetupGrace.inMilliseconds * reaches).clamp(0, 60000));
        w = _legAwaited[p] =
            (since: w.since, reachAt: now.add(backoff), reaches: reaches);
        _vcLog('[HOLLOW-VC] Gossip: no leg to neighbour $p after '
            '${now.difference(w.since).inSeconds} s, reaching for it '
            '(attempt $reaches)');
        unawaited(_rebuildLeg(p));
      }
      if (w.reaches == 0) settling.add(p);
      if (next == null || w.reachAt.isBefore(next)) next = w.reachAt;
    }
    _legGraceTimer?.cancel();
    _legGraceTimer = next == null
        ? null
        : Timer(next.difference(now) + const Duration(milliseconds: 20),
            _sendWants);
    return settling;
  }

  /// A voice [forwarder] forwards for [origin]: decrypted under its own
  /// cryptor, never taken for the forwarder's microphone, never forwarded
  /// again, and silent while [origin] is heard another way.
  Future<void> _receiveForwarded(
      String forwarder, String origin, RTCTrackEvent event) async {
    final trackId = event.track.id;
    if (trackId != null) (_fwdIn[forwarder] ??= {})[trackId] = origin;
    final fc = frameCryptor;
    final receiver = event.receiver;
    // Settled before the first await: the volume follows this handler.
    final heardElsewhere = origin == localPeerId ||
        _peerConnections.containsKey(origin) ||
        _fwdIn.entries.any((e) =>
            e.key != forwarder &&
            e.value.entries.any((t) =>
                t.value == origin &&
                !(_fwdSilent[e.key]?.contains(t.key) ?? false)));
    if (trackId != null && heardElsewhere) {
      (_fwdSilent[forwarder] ??= {}).add(trackId);
    }
    _redirectNewVoice(forwarder, receiver);
    if (fc != null && receiver != null) {
      await fc.rebindReceiver(forwarder, receiver,
          kind: forwardCryptorKind(origin));
    }
    _vcLog('[HOLLOW-VC] Gossip: $forwarder forwards $origin'
        '${heardElsewhere ? ' (heard directly, kept silent)' : ''}');
    if (trackId != null) unawaited(_logForwardedBytes(forwarder, origin, trackId));
  }

  /// Once per forwarded track: its received bytes 2 s and 6 s after it
  /// landed, so a run can tell a forward that flows from one that does not.
  Future<void> _logForwardedBytes(
      String forwarder, String origin, String trackId) async {
    var at = 0;
    for (final second in const [2, 6]) {
      await Future<void>.delayed(Duration(seconds: second - at));
      at = second;
      final pc = _peerConnections[forwarder];
      if (pc == null) return;
      try {
        for (final r in await pc.getStats()) {
          if (r.type == 'inbound-rtp' &&
              r.values['trackIdentifier'] == trackId) {
            _vcLog('[HOLLOW-VC] Gossip: forwarded $origin via $forwarder '
                'bytesReceived=${r.values['bytesReceived']} at ${second}s');
          }
        }
      } catch (_) {}
    }
  }

  /// Awaited: Windows publishes on a worker, so the offer and the SFrame
  /// sender bind must wait for it.
  Future<void> _addLocalAudioTracks(String peerId, RTCPeerConnection pc) async {
    final stream = _localAudioStream;
    final track = stream?.getAudioTracks().firstOrNull;
    if (track != null) await _sendMicTo(peerId, pc, track, stream!);
  }

  /// Our running camera onto a leg that came up after it, or was busy when it
  /// turned on, and offered there. True when that offer left.
  Future<bool> _bringCamera(String peerId, RTCPeerConnection pc) async {
    _pendingCameraReneg.remove(peerId);
    return _isCameraOn &&
        await _withCamera(() => _bringCameraLocked(peerId, pc));
  }

  Future<bool> _bringCameraLocked(String peerId, RTCPeerConnection pc) async {
    final stream = _localVideoStream;
    if (!_isCameraOn ||
        stream == null ||
        !identical(_peerConnections[peerId], pc)) {
      return false;
    }
    if (!_settled(peerId, pc)) {
      _pendingCameraReneg.add(peerId);
      return false;
    }
    // A device or mode change already put it there, before the leg came up.
    final there =
        (await pc.getSenders()).any((s) => s.track?.kind == 'video');
    if (there) {
      if (!await _enableSframeSenderVideo(peerId, pc)) return false;
    } else {
      if (await _sendCameraTo(peerId, pc, stream) != true) return false;
      _cameraOnLeg(peerId, pc);
    }
    _vcLog('[HOLLOW-VC] Camera on, sending a renegotiation to $peerId');
    await _sendRenegotiationOffer(peerId);
    return true;
  }

  /// Adds the candidates held for [pc] once [remoteSdp] is set on it, only
  /// those of that session, and stops if the leg is replaced meanwhile.
  Future<void> _flushPendingCandidates(
      String peerId, RTCPeerConnection pc, String remoteSdp) async {
    final pending = _pendingCandidates.remove(peerId);
    if (pending == null || pending.isEmpty) return;
    final ready = [
      for (final ice in pending)
        if (candidateFitsRemoteSdp(ice.candidate ?? '', remoteSdp)) ice,
    ];
    final stale = pending.length - ready.length;
    _vcLog('[HOLLOW-VC] Flushing ${ready.length} pending ICE candidates for '
        '$peerId${stale > 0 ? ' ($stale from an earlier session dropped)' : ''}');
    for (final ice in ready) {
      if (!identical(_peerConnections[peerId], pc)) return;
      try {
        await pc.addCandidate(ice);
      } catch (e) {
        _vcLog('[HOLLOW-VC] addCandidate (flushed) failed: $e');
      }
    }
  }

  String _mungeOpusParams(String sdp) {
    final opusPt = _findOpusPayloadType(sdp);
    if (opusPt == null) return sdp;

    final params = <String>[
      'minptime=10',
      'useinbandfec=1',
      'maxaveragebitrate=$opusBitrate',
      if (opusStereo) 'stereo=1',
      if (opusStereo) 'sprop-stereo=1',
    ];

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
      return _insertOpusFmtpLine(
          result, opusPt, '$fmtpPrefix${params.join(';')}');
    }
    return result.join('\r\n');
  }

  /// Payload type of the opus/48000 rtpmap entry, or null if absent.
  String? _findOpusPayloadType(String sdp) {
    for (final line in sdp.split('\r\n')) {
      final match =
          RegExp(r'a=rtpmap:(\d+)\s+opus/48000', caseSensitive: false)
              .firstMatch(line);
      if (match != null) {
        return match.group(1);
      }
    }
    return null;
  }

  /// Inserts [fmtpLine] right after the opus rtpmap line and rejoins the
  /// SDP, for an SDP with no existing a=fmtp line for opus.
  String _insertOpusFmtpLine(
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

  /// Constrains the transceiver carrying [trackId] on [pc] to VP8 only, plus
  /// rtx/red/ulpfec. VP8 is software everywhere and is what negotiation picks
  /// anyway; H.265/AV1 payload types kill the iOS answerer, and even H264/VP9
  /// entries make iOS's FIRST call fail applying its own answer while its
  /// hardware codec path is cold. Also covers Apple's H.264 profile not
  /// decoding on Windows libwebrtc.
  Future<void> _preferVp8ForVideoTrackOnPc(
      RTCPeerConnection pc, String trackId) async {
    try {
      final (safe, all) = await _vp8VideoCodecs();
      if (safe.isEmpty) return;
      final transceivers = await pc.getTransceivers();
      for (final t in transceivers) {
        if (t.sender.track?.id == trackId) {
          await t.setCodecPreferences(safe);
          _vcLog('[HOLLOW-VC] Constrained camera codecs for track $trackId '
              '(${safe.length}/${all.length} kept)');
          return;
        }
      }
    } catch (e) {
      _vcLog('[HOLLOW-VC] _preferVp8ForVideoTrackOnPc failed: $e');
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

  /// Every video section of a re-offer, VP8 only. Each leg's first offer asks
  /// to receive video, so a leg we answered keeps the offerer's codec list,
  /// and an iOS re-offer carrying its H.264/H.265/AV1 entries fails to apply.
  Future<void> _offerVideoAsVp8Only(RTCPeerConnection pc) async {
    final List<RTCRtpCodecCapability> safe;
    final List<RTCRtpTransceiver> transceivers;
    try {
      (safe, _) = await _vp8VideoCodecs();
      if (safe.isEmpty) return;
      transceivers = await pc.getTransceivers();
    } catch (e) {
      _vcLog('[HOLLOW-VC] Video codec narrowing before a re-offer failed: $e');
      return;
    }
    // One transceiver at a time: a stopped one throws, and the rest must
    // still leave VP8-only.
    for (final t in transceivers) {
      // A stopped section takes no codec preferences, and is never offered.
      if (t.stoped) continue;
      try {
        if (t.receiver.track?.kind == 'video' ||
            t.sender.track?.kind == 'video') {
          await t.setCodecPreferences(safe);
        }
      } catch (e) {
        _vcLog('[HOLLOW-VC] Video codec narrowing skipped a transceiver: $e');
      }
    }
  }
}
