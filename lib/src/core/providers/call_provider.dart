import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/call_invite_decision.dart';
import 'package:hollow/src/core/call_setup_trace.dart';
import 'package:hollow/src/core/models/call_record.dart';
import 'package:hollow/src/core/mute_deafen.dart';
import 'package:hollow/src/core/providers/camera_blur_provider.dart';
import 'package:hollow/src/core/providers/camera_quality_provider.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/core/services/camera_lane.dart';
import 'package:hollow/src/core/providers/call_records_provider.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/audio_route_provider.dart';
import 'package:hollow/src/core/providers/ice_config_provider.dart';
import 'package:hollow/src/core/providers/no_turn_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/link_health_provider.dart';
import 'package:hollow/src/core/providers/lost_call_provider.dart';
import 'package:hollow/src/core/providers/call_delay_provider.dart';
import 'package:hollow/src/core/providers/media_route_provider.dart';
import 'package:hollow/src/core/providers/phone_away_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/recording_provider.dart';
import 'package:hollow/src/core/providers/relay_domain_provider.dart';
import 'package:hollow/src/core/providers/speaking_provider.dart';
import 'package:hollow/src/core/providers/voice_level_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/sibling_call_provider.dart';
import 'package:hollow/src/core/providers/conference_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart' show ProviderRead;
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/audio_route.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/ice_repair.dart';
import 'package:hollow/src/core/services/ice_route_probe.dart';
import 'package:hollow/src/core/services/link_watchdog.dart';
import 'package:hollow/src/core/services/macos_version.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/call_audio_hold.dart';
import 'package:hollow/src/core/services/realtime_session_flag.dart';
import 'package:hollow/src/core/services/setup_failure_grace.dart';
import 'package:hollow/src/core/services/screen_audio_receiver.dart';
import 'package:hollow/src/core/services/share_audio_level.dart';
import 'package:hollow/src/core/services/share_frame_rate.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/sdp_sections.dart';
import 'package:hollow/src/core/services/share_sframe.dart';
import 'package:hollow/src/core/services/share_sound.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_chain_native.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/core/viewer_display.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/components/hollow_toast.dart';

import '../../rust/api/network.dart' as network_api;

/// Log to hollow_debug.log (visible in release builds).
void _callLog(String msg) {
  network_api.logFromDart(message: msg);
}

/// Status of the current call.
enum CallStatus { idle, ringing, connecting, active }

/// Direction of the call.
enum CallDirection { outgoing, incoming }

/// Immutable state for the current call.
class CallState {
  final CallStatus status;
  final String? peerId;
  final String? callId;
  final CallDirection? direction;
  final bool isMuted;
  final DateTime? startedAt;
  final bool isVideoEnabled;

  /// Local camera facing (true = front). Local previews mirror only the
  /// front camera — a mirrored back camera shows text reversed.
  final bool isFrontCamera;
  final bool remoteVideoEnabled;
  final bool isVideoCall;
  final bool isScreenSharing;
  final bool remoteScreenSharing;

  /// Opt-in watching (issue #38): the remote share never streams to us until
  /// we pressed Watch — [remoteScreenSharing] alone is just the badge.
  final bool watchingRemoteShare;

  /// Sharer side: the peer asked to receive our share, so our own share can
  /// say who is watching it.
  final bool peerWatchingMyShare;

  /// Viewer asked for SOURCE quality on the remote share. OFF by default: the
  /// sharer clamps to our display until this is on. Per watch session, never sticky.
  final String sframeKey; // hex-encoded 32-byte SFrame key for E2EE
  // Speaking (VAD) state lives in callSpeakingProvider, not here: it flips
  // 1-4x/sec while talking and would rebuild every callProvider watcher.

  /// Mobile audio route: true = loudspeaker, false = earpiece.
  final bool isSpeakerOn;

  /// Local deafen state (remote audio silenced, mic muted).
  final bool isDeafened;

  /// Remote peer's mute/deafen state (synced via 'audio_state' signals).
  final bool remoteMuted;
  final bool remoteDeafened;

  /// Quality label for the local screen share (e.g. "1080p60"). Null when not sharing.
  final String? screenShareLabel;

  /// Quality label for the remote peer's screen share. Null when they're not sharing.
  final String? remoteScreenShareLabel;

  /// Bumped whenever a remote video renderer becomes ready. The renderer lives
  /// outside this state (on VoiceService), so without this the UI never rebuilds
  /// when the track arrives AFTER the video_state signal.
  final int remoteVideoTrackSeq;

  /// The DEVICE that took our outgoing call. An incoming call's [peerId] is
  /// already the device that rang.
  final String? answeredBy;

  const CallState({
    this.status = CallStatus.idle,
    this.peerId,
    this.callId,
    this.direction,
    this.isMuted = false,
    this.startedAt,
    this.isVideoEnabled = false,
    this.isFrontCamera = true,
    this.remoteVideoEnabled = false,
    this.isVideoCall = false,
    this.isScreenSharing = false,
    this.remoteScreenSharing = false,
    this.watchingRemoteShare = false,
    this.peerWatchingMyShare = false,
    this.sframeKey = '',
    this.isSpeakerOn = false,
    this.isDeafened = false,
    this.remoteMuted = false,
    this.remoteDeafened = false,
    this.screenShareLabel,
    this.remoteScreenShareLabel,
    this.remoteVideoTrackSeq = 0,
    this.answeredBy,
  });

  CallState copyWith({
    CallStatus? status,
    String? peerId,
    String? callId,
    CallDirection? direction,
    bool? isMuted,
    DateTime? startedAt,
    bool? isVideoEnabled,
    bool? isFrontCamera,
    bool? remoteVideoEnabled,
    bool? isVideoCall,
    bool? isScreenSharing,
    bool? remoteScreenSharing,
    bool? watchingRemoteShare,
    bool? peerWatchingMyShare,
    String? sframeKey,
    bool? isSpeakerOn,
    bool? isDeafened,
    bool? remoteMuted,
    bool? remoteDeafened,
    String? screenShareLabel,
    bool clearScreenShareLabel = false,
    String? remoteScreenShareLabel,
    bool clearRemoteScreenShareLabel = false,
    int? remoteVideoTrackSeq,
    String? answeredBy,
  }) =>
      CallState(
        status: status ?? this.status,
        peerId: peerId ?? this.peerId,
        callId: callId ?? this.callId,
        direction: direction ?? this.direction,
        isMuted: isMuted ?? this.isMuted,
        startedAt: startedAt ?? this.startedAt,
        isVideoEnabled: isVideoEnabled ?? this.isVideoEnabled,
        isFrontCamera: isFrontCamera ?? this.isFrontCamera,
        remoteVideoEnabled: remoteVideoEnabled ?? this.remoteVideoEnabled,
        isVideoCall: isVideoCall ?? this.isVideoCall,
        isScreenSharing: isScreenSharing ?? this.isScreenSharing,
        remoteScreenSharing: remoteScreenSharing ?? this.remoteScreenSharing,
        watchingRemoteShare: watchingRemoteShare ?? this.watchingRemoteShare,
        peerWatchingMyShare: peerWatchingMyShare ?? this.peerWatchingMyShare,
        sframeKey: sframeKey ?? this.sframeKey,
        isSpeakerOn: isSpeakerOn ?? this.isSpeakerOn,
        isDeafened: isDeafened ?? this.isDeafened,
        remoteMuted: remoteMuted ?? this.remoteMuted,
        remoteDeafened: remoteDeafened ?? this.remoteDeafened,
        screenShareLabel: clearScreenShareLabel
            ? null
            : (screenShareLabel ?? this.screenShareLabel),
        remoteScreenShareLabel: clearRemoteScreenShareLabel
            ? null
            : (remoteScreenShareLabel ?? this.remoteScreenShareLabel),
        remoteVideoTrackSeq: remoteVideoTrackSeq ?? this.remoteVideoTrackSeq,
        answeredBy: answeredBy ?? this.answeredBy,
      );

  static const idle = CallState();
}

/// Whether a phone's 1:1 call starts on the loud route. A video call is
/// hands-free by nature, so [startOnSpeaker] only decides voice calls.
bool dmCallStartsLoud({required bool video, required bool startOnSpeaker}) =>
    video || startOnSpeaker;

class CallNotifier extends Notifier<CallState> {
  VoiceService? _voiceService;
  Timer? _ringTimer;

  /// When the current call began ringing, for its record in the chat.
  DateTime? _ringStartedAt;

  /// What is tearing the current call down, set by the path that ends it and
  /// read once by [_cleanup]. Unset means the link gave out.
  CallEndCause? _endCause;

  /// The teardown under way, from its first step until the state is idle. Both
  /// sides hanging up at once deliver their `end` while ours still runs; see
  /// [_endOnce].
  Future<void>? _ending;

  /// Why the last call ended, kept past the reset for the OS call mirror
  /// (`os_call_service.dart`), which reads it once the state is idle. Set by
  /// the call's FIRST teardown (no cause = the link gave out, as the record
  /// says); a new call starts with none.
  CallEndCause? get lastEndCause => _lastEndCause;
  CallEndCause? _lastEndCause;
  Timer? _statsTimer;

  /// SECURITY (Phase 6.25): Guard against concurrent renegotiations.
  bool _renegotiationInProgress = false;

  /// What of ours changed while an offer was on its way: another one leaves
  /// once that is answered, or the change would never be announced.
  String? _renegDue;
  Timer? _renegDueTimer;

  /// How long an offer nobody answers holds the next one back.
  @visibleForTesting
  static Duration renegDueWait = const Duration(seconds: 2);

  /// Remote renegotiation offer that arrived while we were busy, processed when
  /// the current one settles: a dropped offer means one-way video.
  String? _queuedRenegOfferPeer;
  String? _queuedRenegOfferPayload;
  int _renegOfferAttempts = 0;

  /// "Direct whenever direct is possible" (see [_scheduleIceRepair]): ONE
  /// repair attempt per call, then we accept whatever ICE chose.
  Timer? _iceRepairTimer;
  bool _iceRepairDone = false;

  /// Holds the call open across network trouble instead of hanging it up, and
  /// governs the outbound camera so the picture degrades before the call does.
  /// This is the ONLY thing allowed to end a call because of network state.
  LinkWatchdog? _linkWatch;

  /// How long a `failed` before this link's first connect is held, waiting
  /// for a late candidate, before it counts as a setup failure.
  @visibleForTesting
  set setupFailureGrace(Duration grace) => _setupFailure.grace = grace;
  Duration get setupFailureGrace => _setupFailure.grace;

  /// A hangup the peer never heard, held for the next time the relay is up.
  ///
  /// Giving up on a link often happens while our OWN relay connection is down,
  /// which is exactly when the `end` signal is dropped before it leaves the
  /// machine, leaving the peer sitting in a call with nobody in it.
  ({String peerId, String callId})? _undeliveredEnd;

  /// A media-session rebuild we are performing because the peer asked for one:
  /// the `sdp_offer` that follows waits for our teardown and is then an INITIAL offer.
  Future<void>? _pendingMediaRestart;

  /// Guards against starting a second rebuild while one is in flight.
  bool _mediaRestartInFlight = false;

  /// When a rebuild last began on EITHER side. Both ends are eligible to
  /// initiate and in the field both did, so whichever starts first owns the
  /// window and the other stands down; two crossing rebuilds tear each other down.
  DateTime? _mediaRestartAt;

  /// How long one rebuild owns the recovery. Comfortably longer than a call
  /// setup, which is what a rebuild is.
  @visibleForTesting
  static Duration mediaRestartWindow = const Duration(seconds: 10);

  bool get _mediaRestartRecentlyStarted => _mediaRestartLeft != null;

  /// How long the rebuild under way still owns the recovery, or null.
  Duration? get _mediaRestartLeft {
    final at = _mediaRestartAt;
    if (at == null) return null;
    final left = mediaRestartWindow - DateTime.now().difference(at);
    return left > Duration.zero ? left : null;
  }

  /// A trust move landed while the call's connection was being built: it is
  /// judged once that connection is up.
  bool _legTrustPending = false;
  bool _endingUntrusted = false;

  /// The side that does not own a trust rebuild waits this long for the
  /// owner's before rebuilding itself.
  @visibleForTesting
  static Duration trustRebuildDelay = const Duration(seconds: 2);
  Timer? _trustRebuildTimer;

  /// What to put back once the rebuilt session connects: a rebuild is a fresh
  /// peer connection, so mute and camera return at their defaults.
  ///
  /// A LATCH, never an assignment: a rebuild clears `isVideoEnabled` as it
  /// starts, so a second claim on the same recovery would forget the camera.
  bool _restoreVideoAfterRestart = false;

  /// Remember that the camera was on before a rebuild took it down. Whether
  /// its person still wants it is asked when it comes back.
  void _claimVideoRestore() {
    if (state.isVideoEnabled) _restoreVideoAfterRestart = true;
  }

  /// The person's last press on Camera in this call, answered or not; null
  /// before the first. Nothing the app does by itself goes against an "off".
  bool? _cameraPressed;

  /// Nobody looks at this phone, so our camera is closed (R-ME-30).
  bool _phoneAway = false;

  /// The call whose camera comes on by itself once the person looks and the
  /// connection is up. By id, so nothing of it reaches the next call.
  String? _cameraWaitsIn;
  bool get _cameraWaits =>
      _cameraWaitsIn != null && _cameraWaitsIn == state.callId;

  /// The calls whose camera is being started, one entry per start.
  final List<String?> _cameraStarts = [];

  /// From a rebuild's first step until the fresh connection is up: a camera
  /// started in between finds nothing to go on.
  bool _mediaRebuilding = false;

  /// Our camera is off now and comes on without another press.
  bool get cameraComing =>
      _cameraWaits || _cameraStarts.contains(state.callId);

  /// Last user-chosen remote volume — restored when un-deafening.
  double _lastRemoteVolume = 1.0;

  /// How loud the peer plays, 0.0-2.0, for the volume slider to start from.
  double get remoteVolume => _lastRemoteVolume;

  /// Separate PCs for screen sharing (one per direction).
  ScreenShareService? _outgoingScreenShare; // We share our screen to them
  ScreenAudioReceiver? _screenAudioRenderer;
  ScreenShareService? _incomingScreenShare; // They share their screen to us

  /// The sharer's candidates that came while we had no leg for them: up to
  /// 0.15.2 a sharer sends them before its offer. Bounded, the peer picks how
  /// many there are.
  final List<RTCIceCandidate> _earlyShareIce = [];
  static const _maxEarlyShareIce = 64;

  /// The call's share cryptors, kept apart from the voice session's so a
  /// media rebuild leaves a live share sealed (R-ME-01).
  Future<FrameCryptorService?>? _shareCryptors;

  /// The call [_shareCryptors] was keyed for, and the call whose end began:
  /// a leg resuming during that end makes none under its key (R-ME-01).
  String? _shareCryptorsCall;
  String? _shareCryptorsEnded;

  /// Test seam: the native side of the share cryptors.
  @visibleForTesting
  FrameCryptorFactory? debugShareCryptorFactory;

  /// Whether the call's peer marks its share descriptions
  /// (`share_sframe.dart`); such a build names in each offer what it sealed.
  /// Null until one of its share descriptions arrives.
  bool? _peerMarksShares;

  /// The share kinds a 0.15.0 peer still holds a cryptor for. It keeps one per
  /// kind and direction in the call's cryptor service until a media rebuild,
  /// so only its first leg of a kind is sealed, and ours must match each leg
  /// or the share freezes: kinds it opened (it answered one of our offers) and
  /// kinds it sealed (it offered us a leg).
  final Set<String> _oldViewerHolds = {};
  final Set<String> _oldSharerHolds = {};

  /// Each share leg's own cryptor name: closing a leg drops only its cryptors,
  /// and a new leg never finds an earlier leg's.
  final Expando<String> _shareLegNames = Expando<String>();
  int _shareLegSeq = 0;

  /// Each outgoing leg's offer session id, which a marking viewer's answer
  /// names; an answer naming another leg is dropped.
  final Expando<String> _shareLegOffers = Expando<String>();

  /// A media rebuild we started beside a peer not known to mark: until our
  /// next share offer, an unmarked answer answers an offer from before our
  /// `media_restart`, and the decryptor it implies died with that peer's
  /// voice session, so it says nothing about what the peer holds.
  bool _answersPredateOurRebuild = false;

  /// Its twin for the shares we watch: until our next `screen_watch`, an
  /// unmarked offer was sealed before our `media_restart` reached that peer,
  /// by an encryptor that died with its voice session.
  bool _offersPredateOurRebuild = false;

  /// Our media rebuild's offer is out beside such a peer. The peer answers it
  /// only after our `media_restart`, so from that answer on every share offer
  /// and answer it sends postdates the rebuild ([_answersPredateOurRebuild]
  /// and its twin end there). [_peerVoiceSession] is the session id the
  /// peer's voice descriptions named before the rebuild: an answer naming it
  /// still comes from the old connection.
  bool _rebuildAnswerAwaited = false;
  String? _peerSessionBeforeRebuild;
  String? _peerVoiceSession;

  /// What each leg sealed or opened, and the watched leg's last decryptor
  /// state, for the fleet probe ([shareSealProbe]).
  final Expando<List<String>> _shareLegKinds = Expando<List<String>>();
  FrameCryptorState? _shareTxState;
  FrameCryptorState? _shareRxState;

  /// The live share legs as the fleet probe reads them: each leg's cryptor
  /// name and what it sealed or opened, and the last cryptor state each way.
  @visibleForTesting
  String get shareSealProbe {
    String side(ScreenShareService? leg) {
      if (leg == null) return '-';
      final kinds = _shareLegKinds[leg];
      return '${_shareLegNames[leg] ?? '?'}:'
          '${kinds == null ? '?' : kinds.isEmpty ? 'none' : kinds.join('+')}';
    }

    return 'out=${side(_outgoingScreenShare)} in=${side(_incomingScreenShare)} '
        'tx=${_shareTxState?.name ?? '-'} rx=${_shareRxState?.name ?? '-'}';
  }

  /// A media rebuild beside a peer not known to mark its shares: its share
  /// cryptors died with its voice session, so ours went too, and the legs are
  /// offered or watched again once the rebuilt session connects.
  bool _shareLegsStale = false;

  /// By cryptor kind, how long the watched leg's decryptor has failed: a picture
  /// that opens says nothing of a sound that does not.
  final Map<String, Timer> _shareDecryptTimers = {};
  void _cancelDecryptTimers() {
    for (final timer in _shareDecryptTimers.values) {
      timer.cancel();
    }
    _shareDecryptTimers.clear();
  }

  int _shareRewatches = 0;

  /// How long the share we watch may fail to decrypt before it is watched again.
  @visibleForTesting
  static Duration shareDecryptGrace = const Duration(seconds: 4);

  /// True while the entire-screen anti-echo voice redirect is armed (Windows):
  /// the call voice renders out-of-process so the capture can exclude its pid.
  bool _voiceRedirectActive = false;

  /// Bumped by every share teardown, so a start still at its picker knows it
  /// lost the share; [_dmShareStarting] refuses a second picker meanwhile.
  int _dmShareGen = 0;
  bool _dmShareStarting = false;

  RTCVideoRenderer? get screenShareRenderer =>
      _incomingScreenShare?.remoteRenderer;

  /// Renderer for the local outgoing screen share, bound to the provider-owned
  /// capture stream so the preview lives before the peer opts in (issue #38).
  RTCVideoRenderer? get localScreenShareRenderer =>
      _dmScreenPreviewRenderer ?? _outgoingScreenShare?.localRenderer;

  /// Capture stream + preview owned by the PROVIDER (not the share PC), so
  /// capture/preview live independently of whether the peer watches.
  MediaStream? _dmScreenStreamValue;
  MediaStream? get _dmScreenStream => _dmScreenStreamValue;
  set _dmScreenStream(MediaStream? capture) {
    _dmScreenStreamValue = capture;
    ShareCapture.noteOwnShare(ShareOwner.dmCall, capture);
  }
  RTCVideoRenderer? _dmScreenPreviewRenderer;
  Timer? _dmScreenTrackPoller;

  /// Sharer side: the peer asked to receive our share.
  bool _dmPeerWantsShare = false;

  /// Sharer side: the peer's display resolution + source-quality request, which
  /// clamps their encoder to what they can show. 0x0 = unknown = no clamp.
  int _dmViewerWidth = 0;
  int _dmViewerHeight = 0;

  /// Sharer side: the peer's newest watch takes the share's sound as a track.
  bool _dmViewerTakesTrack = false;

  /// This share's sound track quit for good: its legs carry none any more.
  bool _dmSoundGivenUp = false;

  /// Each outgoing leg's own sound track. One per leg, not per share: an unwatch
  /// has to end the capture before it disarms the voice redirect.
  final Expando<ShareSound> _shareLegSounds = Expando<ShareSound>();

  /// Viewer side: "offer never came" timeout after pressing Watch.
  Timer? _dmWatchConnectTimer;

  // Share parameters, kept for the deferred offer (sent on screen_watch).
  int _dmShareMaxWidth = 1920;
  int _dmShareMaxHeight = 1080;
  int _dmShareFps = 30;
  bool _dmShareAudio = false;
  int _dmSharePid = 0;
  int _dmShareHwnd = 0;
  ScreenContentProfile _dmShareProfile = ScreenContentProfile.motion;

  /// The call's media service, made once. Overridden in tests, which stand in
  /// a service that needs no WebRTC.
  @visibleForOverriding
  VoiceService createVoiceService() => VoiceService(
      localPeerId: ref.read(identityProvider).peerId ?? '',
      iceServers: ref.read(iceConfigProvider),
      relayDomain: ref.read(relayDomainProvider));

  VoiceService get _service {
    if (_voiceService == null) {
      // Every leg's ICE servers come from its own peer's trust (HOL-SEC-237).
      _voiceService = createVoiceService()..iceConfigFor = legIceConfig;
      _wireCallbacks();
    } else {
      // Keep ICE config up to date (TURN credentials refresh).
      _voiceService!.iceServers = ref.read(iceConfigProvider);
    }
    // Use .valueOrNull: async providers may still be loading on first access.
    _voiceService!.preferredAudioInputDeviceId =
        ref.read(audioInputDeviceProvider).valueOrNull;
    _voiceService!.preferredAudioOutputDeviceId =
        ref.read(audioOutputDeviceProvider).valueOrNull;
    _voiceService!.preferredCameraDeviceId =
        ref.read(cameraDeviceProvider).valueOrNull;
    _voiceService!.voiceChain =
        ref.read(voiceChainSettingsProvider).valueOrNull ??
            VoiceChainSettings.defaults;
    // Loading these hands the input threshold to the capture processor.
    ref.read(inputThresholdEnabledProvider);
    ref.read(inputThresholdDbProvider);
    return _voiceService!;
  }

  /// Expose the VoiceService so UI can access video renderers.
  VoiceService? get voiceService => _voiceService;

  @override
  CallState build() {
    ref.listen(siblingCallProvider, (_, _) => _onSiblingCall());
    // A block, here or on another of our devices, ends a call with that person
    // at once, ringing or live.
    ref.listen<Set<String>>(blockedUsersProvider, (_, _) => _endIfPeerBlocked());
    ref.listen(legTrustRevisionProvider, (_, _) => _rejudgeCallLegs());
    ref.listen<Duration>(voicePollIntervalProvider,
        (_, next) => _voiceService?.setPollInterval(next));
    // A call that never reached media never touched the route, so its
    // teardown must not reset it (a ring declined inside a voice room).
    listenSelf((_, next) {
      if (next.status == CallStatus.connecting ||
          next.status == CallStatus.active) {
        _ownsRoute = true;
      }
    });
    return const CallState();
  }

  /// One call at a time for the identity: a sibling that just went into a call
  /// stops a ring here. The same person means that sibling answered this very
  /// call, a voice channel or meeting rings on that device alone (as the node
  /// decides for a fresh invite), and a DM call with anyone else is busy.
  void _onSiblingCall() {
    final elsewhere = ref.read(callElsewhereProvider);
    if (elsewhere == null ||
        state.status != CallStatus.ringing ||
        state.direction != CallDirection.incoming) {
      return;
    }
    final peerId = state.peerId!;
    final callId = state.callId!;
    final links = ref.read(deviceLinkProvider);
    if (!elsewhere.isDmCall || elsewhere.peer == links.identityOf(peerId)) {
      unawaited(_endOnce(CallEndCause.answeredElsewhere, _cleanup));
    } else {
      unawaited(_endOnce(CallEndCause.ringTimeout, () {
        _sendSignal(peerId, 'busy', callId);
        return _cleanup();
      }));
    }
  }

  bool _isBlocked(String peerId) =>
      ref.read(peerBlockedProvider(peerId));

  void _endIfPeerBlocked() {
    final peerId = state.peerId;
    if (state.status == CallStatus.idle || peerId == null) return;
    if (!_isBlocked(peerId)) return;
    _callLog('[HOLLOW-CALL] Ending call=${state.callId}: the peer was blocked');
    unawaited(endCall().catchError((Object _) {}));
  }

  /// Who we trust moved (HOL-SEC-237). A call with a device that is no longer
  /// a friend's or ours ends: both nodes drop its signals from then on, so no
  /// leg could be rebuilt and a direct one would keep reaching our host
  /// sockets. A leg built direct to a device still trusted but now relayed
  /// (Always relay) is rebuilt relay-only. Never the reverse: a loosened
  /// verdict waits for the next natural rebuild. The rebuild owner (as for ICE
  /// repair) rebuilds at once, the other side only if no rebuild of the
  /// owner's reached it.
  void _rejudgeCallLegs({bool connected = false}) {
    final peerId = state.peerId;
    if (peerId == null || state.status == CallStatus.idle) return;
    // The block listener ends that call.
    if (_isBlocked(peerId)) return;
    if (!legRelayOnly(peerId)) return;
    final device = _legDevice;
    if (device != null && !_stillTrusted(device)) {
      // Several trust inputs move for one unfriend; the call ends once.
      if (_endingUntrusted) return;
      _endingUntrusted = true;
      _callLog('[HOLLOW-CALL] Ending call=${state.callId}: the peer is no '
          'longer a friend');
      unawaited(endCall().catchError((Object _) {}));
      return;
    }
    _tightenShareLegs();
    final svc = _voiceService;
    if (svc != null && svc.peerConnection != null && svc.relayOnly) return;
    if (svc == null ||
        svc.peerConnection == null ||
        _mediaRestartInFlight ||
        (!connected && state.status != CallStatus.active)) {
      _legTrustPending = true;
      return;
    }
    if (shouldInitiateIceRepair(localPeerId, peerId)) {
      _rebuildIfStillDirect();
      return;
    }
    _trustRebuildTimer?.cancel();
    _trustRebuildTimer = Timer(trustRebuildDelay, _rebuildIfStillDirect);
  }

  /// Rust's trust read on the call's device. A read that fails is no proof
  /// the friendship ended: the leg is rebuilt relay-only instead.
  bool _stillTrusted(String device) {
    try {
      return network_api.peerLegTrusted(
          localMaster: localPeerId, peerId: device);
    } catch (e) {
      _callLog('[HOLLOW-CALL] Trust read unavailable ($e), keeping the call');
      return true;
    }
  }

  void _rebuildIfStillDirect() {
    final peerId = state.peerId;
    final svc = _voiceService;
    if (peerId == null || state.status != CallStatus.active) return;
    if (svc == null || svc.peerConnection == null || svc.relayOnly) return;
    if (!legRelayOnly(peerId)) return;
    _callLog('[HOLLOW-CALL] Leg policy for call=${state.callId} moved to '
        'relay-only, rebuilding the media session');
    unawaited(_restartMediaSession(trustMoved: true));
  }

  /// The call's share legs, either way, rebuilt from the verdict now.
  void _tightenShareLegs() {
    if (state.status != CallStatus.active) return;
    final outgoing = _outgoingScreenShare;
    if (outgoing != null && !outgoing.relayOnly) {
      _callLog('[HOLLOW-CALL] Our share leg moved to relay-only, offering it '
          'again');
      unawaited(_sendDmScreenOffer().catchError((Object _) {}));
    }
    final incoming = _incomingScreenShare;
    if (incoming != null && !incoming.relayOnly && state.watchingRemoteShare) {
      _callLog('[HOLLOW-CALL] The share leg we watch moved to relay-only, '
          'watching it again');
      unawaited(() async {
        await stopWatchingRemoteScreenShare();
        await watchRemoteScreenShare();
      }().catchError((Object _) {}));
    }
  }

  /// Says why a call cannot start here, when another of our devices is in one.
  bool _blockedElsewhere() {
    final elsewhere = ref.read(callElsewhereProvider);
    if (elsewhere == null) return false;
    _showToast(callElsewhereReason(elsewhere));
    return true;
  }

  /// The call's receiver of the peer's share audio, while it holds the shared
  /// `onScreenAudioReceived` slot (a voice channel sets the same slot).
  void Function(String peerId, Uint8List data)? _shareAudioRx;

  @visibleForTesting
  void Function(String peerId, Uint8List data)? get debugShareAudioRx =>
      _shareAudioRx;

  @visibleForTesting
  void debugListenForShareAudio() => _listenForShareAudio();

  void _listenForShareAudio() {
    final webrtc = ref.read(webRtcProvider.notifier).service;
    final rx = _shareAudioRx = (fromPeer, data) async {
      if (!acceptsShareAudioFrom(fromPeer)) return;
      if (_screenAudioRenderer == null) {
        _screenAudioRenderer = ScreenAudioReceiver.forPlatform();
        final ok = await _screenAudioRenderer!.start();
        if (!ok) {
          _screenAudioRenderer = null;
          return;
        }
        ShareAudioLevel.attach(_screenAudioRenderer!);
      }
      _screenAudioRenderer?.pushPacket(data);
    };
    webrtc.onScreenAudioReceived = rx;
  }

  void _wireCallbacks() {
    _voiceService!.isCallLive = () => state.status != CallStatus.idle;
    _voiceService!.onMicResent =
        () => unawaited(_sendDeviceSwitchReneg('mic-heal'));
    _voiceService!.onMediaRebuildWanted = _spacedMediaRebuild;
    // It reads as muted, so nobody talks into silence; an unmute tries again.
    _voiceService!.onMicUnsealed = () {
      if (!state.isMuted && !state.isDeafened) _setMic(_micModel.tapMute());
    };
    _voiceService!.cameraModeFor = () => loadCameraMode(ref);
    final blur = cameraBlurLines(ref);
    _voiceService!
      ..cameraBlurFor = blur.saved
      ..onCameraBlur = blur.live
      // Its next start, when the person is back, tells what is still wrong.
      ..onCameraBlurProblem = (problem) {
        if (!_cameraWaits) blur.problem(problem);
      }
      ..onCameraBlurWaived = blur.waived;
    _voiceService!.onCameraLadder = (ladder, {required started}) => started
        ? _linkWatch?.cameraStarted(ladder)
        : _linkWatch?.setLadder(ladder);
    _voiceService!.onCameraChange = (change) => switch (change) {
          CameraChange.reopened => unawaited(_sendDeviceSwitchReneg('camera')),
          CameraChange.lost => unawaited(_onCameraLost()),
        };
    // SFrame heal-lite: on sustained cryptor failure the service rebinds its
    // receiver and pings us to re-apply the static call key.
    _voiceService!.onSframeHealNeeded = () {
      final peerId = state.peerId;
      final keyHex = state.sframeKey;
      if (peerId == null || keyHex.isEmpty) return;
      debugPrint('[HOLLOW-CALL] SFrame heal — re-applying call key');
      _voiceService!
          .setSframeKey(peerId, _hexToBytes(keyHex))
          .catchError((_) {});
    };
    _voiceService!.onConnected = (peerId) {
      debugPrint('[HOLLOW-CALL] Voice connected with $peerId');
      // After this callback has marked the call active.
      if (_legTrustPending) {
        _legTrustPending = false;
        scheduleMicrotask(() => _rejudgeCallLegs(connected: true));
      }
      // A rebuilt media session lands here with the call ALREADY active, so mute
      // and camera came back at their defaults and must be re-applied.
      if (state.status == CallStatus.active) _restoreAfterMediaRestart();
      // Media is flowing — emit the setup timeline (see call_setup_trace.dart).
      CallSetupTrace.finishCurrent();
      if (state.status == CallStatus.connecting) {
        state = state.copyWith(
          status: CallStatus.active,
          startedAt: DateTime.now(),
        );
        // Connected: the twin of the hang-up cue in `_cleanup()`, edge-only.
        SoundService.instance.play(HollowSound.joinVoice, duringCall: true);
        // In PTT mode the mic starts gated until the key is held (issue #38).
        _applyTxGate();
        _scheduleStatsDump(peerId);
        _scheduleIceRepair(peerId);
        _startLinkWatch(peerId);

        // Voice chain checks for the call's life once frames flow: log its
        // state (frames > 0 is the proof it ran) and fall back to WebRTC NS
        // when its noise suppression cannot run here, a late create failure
        // or a mid-call panic included.
        final nsService = _voiceService;
        if (nsService != null) {
          unawaited(VoiceChainWatch.run(
            judge: () async {
              try {
                final again = await nsService.reconcileVoiceChain();
                if (again) await _sendDeviceSwitchReneg('voice-ns-fallback');
              } catch (e) {
                _callLog('[HOLLOW-CALL] Voice chain check failed: $e');
              }
              return nsService.lastVoiceChainState;
            },
            keepGoing: () =>
                identical(_voiceService, nsService) &&
                state.status == CallStatus.active &&
                !nsService.voiceChainFallbackOn,
          ));
        }

        // A phone call starts loud (#154; a headset still wins); "Start calls
        // on the speaker" off sends a voice call to the earpiece.
        _setSpeakerRoute(dmCallStartsLoud(
          video: state.isVideoCall,
          startOnSpeaker: _startOnSpeaker ?? kStartCallsOnSpeakerDefault,
        ));
        _applyLateStartRoute();

        // VAD writes go to callSpeakingProvider, not CallState, so a flip rebuilds
        // only the avatar glow. stopVad() emits (false,false), resetting it on hangup.
        _voiceService!.onSpeakingChanged = (localSpeaking, remoteSpeaking) {
          ref.read(callSpeakingProvider.notifier).set(
                local: localSpeaking,
                remote: remoteSpeaking,
              );
          // Sidechain: anyone talking pulls received share audio down.
          ShareAudioLevel.setSpeaking(localSpeaking || remoteSpeaking);
        };
        // Levels ride their own provider: no speaking-cue widget rebuilds per tick.
        _voiceService!.onLevels = (local, remote) => ref
            .read(callLevelProvider.notifier)
            .set(local: local, remote: remote);
        _voiceService!.pollInterval = ref.read(voicePollIntervalProvider);
        _voiceService!.startVad();

        _listenForShareAudio();

        // Both sides auto-enable the camera once audio is up; a side without a
        // camera sees _setVideo() no-op and stays audio-only. The mid-call
        // addTrack/renegotiate path is the proven flow for cross-peer video.
        if (state.isVideoCall) {
          final autoEnableMs = _cameraAutoEnableDelayMs(peerId);
          _callLog('[HOLLOW-CALL] Video call connected — scheduling '
              'auto-toggle in ${autoEnableMs}ms');
          Future.delayed(Duration(milliseconds: autoEnableMs), () {
            if (state.status == CallStatus.active &&
                state.isVideoCall &&
                !state.isVideoEnabled &&
                _cameraPressed != false) {
              _callLog('[HOLLOW-CALL] Auto-enabling camera for video call');
              // _setVideo re-asserts the speaker route after the renegotiation: a
              // camera flip restarts the platform audio unit and can drop the route.
              _setVideo(true);
            } else {
              _callLog('[HOLLOW-CALL] Auto-toggle skipped: '
                  'status=${state.status} isVideoCall=${state.isVideoCall} '
                  'isVideoEnabled=${state.isVideoEnabled} '
                  'pressed=$_cameraPressed');
            }
          });
        }
      }
    };

    // Transport states go to the hold-open ladder, never straight to a hangup.
    // `disconnected` means ICE consent went unanswered for a couple of seconds,
    // which is a Wi-Fi stutter; answering it with `end` hung up BOTH machines.
    _voiceService!.onTransportState = _onTransportState;

    _voiceService!.onRemoteVideoTrack = (peerId) {
      _callLog('[HOLLOW-CALL] Remote video track/renderer ready for $peerId '
          '(status=${state.status}, remoteVideoEnabled=${state.remoteVideoEnabled})');
      // Don't set remoteVideoEnabled here: SDP negotiation can create video
      // transceivers that fire onTrack even for audio-only calls, so the explicit
      // video_state signal is the only source of truth for the remote camera.
      //
      // DO bump the seq so the UI rebuilds: video_state usually lands BEFORE the
      // track, and nothing else re-triggers a screen built with a null renderer.
      if (state.status != CallStatus.idle) {
        state = state.copyWith(
            remoteVideoTrackSeq: state.remoteVideoTrackSeq + 1);
      }
    };

    // Share-audio playback level: seed the bus and live-update it mid-share. DM
    // calls have no deafen, so clear state a previous voice session left behind.
    ShareAudioLevel.setDeafened(false);
    ShareAudioLevel.setVolumePercent(
        ref.read(shareAudioVolumeProvider).valueOrNull ??
            kShareAudioVolumeDefault);
    ShareAudioLevel.setDuckEnabled(
        ref.read(shareAudioDuckProvider).valueOrNull ?? true);
    ref.listen(shareAudioVolumeProvider, (_, next) {
      ShareAudioLevel.setVolumePercent(
          next.valueOrNull ?? kShareAudioVolumeDefault);
    });
    ref.listen(shareAudioDuckProvider, (_, next) {
      ShareAudioLevel.setDuckEnabled(next.valueOrNull ?? true);
    });

    // Voice chain settings: a live native update; when its noise
    // suppression flips, the WebRTC-NS capture constraint flips with it, so
    // mid-call that means a re-capture + reneg. Guard on prev==next.
    ref.listen(voiceChainSettingsProvider, (prev, next) {
      final settings = next.valueOrNull;
      if (settings == null || prev?.valueOrNull == settings) return;
      unawaited(_applyVoiceChainChange(settings));
    });

    // Live device switching mid-call (Settings > Audio & Video pickers).
    // Guard on prev==next: AsyncNotifier listeners also fire on initial load.
    ref.listen(audioInputDeviceProvider, (prev, next) {
      if (prev?.valueOrNull == next.valueOrNull) return;
      unawaited(_applyInputDeviceChange(next.valueOrNull));
    });
    ref.listen(cameraDeviceProvider, (prev, next) {
      if (prev?.valueOrNull == next.valueOrNull) return;
      unawaited(_applyCameraDeviceChange(next.valueOrNull));
    });
    ref.listen(cameraModeProvider, (prev, next) {
      if (prev == next) return;
      unawaited(_voiceService?.setCameraMode(next).catchError((_) {}) ??
          Future.value());
    });
    listenToCameraBlur(
        ref,
        (on, {required pressed}) =>
            _voiceService?.setCameraBlur(on, pressed: pressed));
    ref.listen(phoneAwayProvider, (_, away) => _followPhone(away));
    _phoneAway = ref.read(phoneAwayProvider);
    unawaited(_voiceService!.setAway(_phoneAway));
    ref.listen(audioOutputDeviceProvider, (prev, next) {
      if (prev?.valueOrNull == next.valueOrNull) return;
      unawaited(
          _voiceService?.setAudioOutputDevice(next.valueOrNull) ??
              Future.value());
    });
  }

  /// Voice chain change: update the service (re-captures the mic in-call
  /// when WebRTC NS flips, same reneg contract as a device switch), then
  /// schedule the fallback check, because a call must never sit with NO
  /// noise suppression while WebRTC NS is off.
  Future<void> _applyVoiceChainChange(VoiceChainSettings settings) async {
    final service = _voiceService;
    if (service == null) return; // no service yet: the next call seeds from it
    final nsWasOn = service.voiceChain.ns.on;
    try {
      final swapped = await service.updateVoiceChain(settings);
      if (swapped) await _sendDeviceSwitchReneg('voice-ns');
    } catch (e) {
      _callLog('[HOLLOW-CALL] Voice chain update failed: $e');
    }
    if (!settings.ns.on || nsWasOn) return;
    unawaited(Future.delayed(const Duration(seconds: 4), () async {
      try {
        final again = await service.reconcileVoiceChain();
        if (again) await _sendDeviceSwitchReneg('voice-ns-fallback');
      } catch (e) {
        _callLog('[HOLLOW-CALL] Voice chain fallback check failed: $e');
      }
    }));
  }

  /// Live mic switch: swap the sender, then renegotiate so the remote stack
  /// picks up the fresh track (an addTrack without reneg is never announced).
  Future<void> _applyInputDeviceChange(String? deviceId) async {
    final service = _voiceService;
    if (service == null) {
      return; // no service yet — the next call seeds from the provider
    }
    try {
      final swapped = await service.setAudioInputDevice(deviceId);
      if (swapped) await _sendDeviceSwitchReneg('mic');
    } catch (e) {
      _callLog('[HOLLOW-CALL] Mic device switch failed: $e');
    }
  }

  /// Live camera switch (only meaningful while the camera is on).
  Future<void> _applyCameraDeviceChange(String? deviceId) async {
    final service = _voiceService;
    if (service == null) return;
    try {
      final swapped = await service.setCameraDevice(deviceId);
      if (swapped) await _sendDeviceSwitchReneg('camera');
    } catch (e) {
      _callLog('[HOLLOW-CALL] Camera device switch failed: $e');
    }
  }

  /// Renegotiate after a mid-call sender swap, same glare guard as [setVideo].
  /// Any new trigger must respect the queue rules (feedback_renegotiation_glare).
  Future<void> _sendDeviceSwitchReneg(String what, {bool force = false}) async {
    final peerId = state.peerId;
    final callId = state.callId;
    if (peerId == null || callId == null) return;
    if (_renegotiationInProgress ||
        !force && !_service.negotiationSettled) {
      _callLog('[HOLLOW-CALL] $what switch: an offer is already on its way, '
          'the next one waits for it');
      _renegWhenSettled(what);
      return;
    }
    _renegotiationInProgress = true;
    try {
      final offerSdp = await _service.createRenegotiationOffer();
      if (offerSdp != null) {
        _sendSignal(
            peerId, 'sdp_offer', jsonEncode({'call_id': callId, 'sdp': offerSdp}));
        _callLog('[HOLLOW-CALL] $what switch: sent renegotiation offer');
      }
    } catch (e) {
      _callLog('[HOLLOW-CALL] $what switch: renegotiation failed: $e');
    } finally {
      _renegotiationInProgress = false;
    }
  }

  void _renegWhenSettled(String what) {
    _renegDue = what;
    _renegDueTimer ??= Timer(renegDueWait, () {
      _renegDueTimer = null;
      _drainRenegDue(force: true);
    });
  }

  void _drainRenegDue({bool force = false}) {
    final what = _renegDue;
    if (what == null || !force && !_service.negotiationSettled) return;
    _dropRenegDue();
    if (_service.hasActiveCall) {
      unawaited(_sendDeviceSwitchReneg(what, force: force));
    }
  }

  void _dropRenegDue() {
    _renegDue = null;
    _renegDueTimer?.cancel();
    _renegDueTimer = null;
  }

  /// The camera would not open again after a change, or could not be sealed.
  Future<void> _onCameraLost() async {
    final peerId = state.peerId;
    final callId = state.callId;
    if (peerId == null || callId == null) return;
    if (state.isVideoEnabled) {
      state = state.copyWith(isVideoEnabled: false);
      SoundService.instance.play(HollowSound.toggle, duringCall: true);
      _sendSignal(peerId, 'video_state',
          jsonEncode({'call_id': callId, 'enabled': false}));
    }
    await _sendDeviceSwitchReneg('camera off');
  }

  void _onTransportState(RTCPeerConnectionState transportState) {
    final watch = _linkWatch;
    if (watch != null) {
      watch.noteTransportState(transportState);
      return;
    }
    // No watchdog yet: the call never connected, so this is call setup.
    if (transportState ==
        RTCPeerConnectionState.RTCPeerConnectionStateClosed) {
      _setupFailure.cancel();
      _callLog('[HOLLOW-CALL] Transport $transportState before connect — '
          'treating as a setup failure');
      unawaited(_endCallForLinkLoss('setup-$transportState'));
      return;
    }
    final wasHolding = _setupFailure.isHolding;
    if (_setupFailure.note(transportState) && !wasHolding) {
      _callLog('[HOLLOW-CALL] Transport failed before connect — holding '
          '${_setupFailure.grace.inSeconds}s for a late candidate');
    }
  }

  late final SetupFailureGrace _setupFailure = SetupFailureGrace(
    onExpired: () {
      _callLog('[HOLLOW-CALL] Transport still failed after the setup grace — '
          'treating as a setup failure');
      unawaited(_endCallForLinkLoss('setup-failed'));
    },
  );

  @visibleForTesting
  void debugTransportState(RTCPeerConnectionState state) =>
      _onTransportState(state);

  @visibleForTesting
  VoiceService get debugVoiceService => _service;

  /// Arms the live call's real link watch, as going active does.
  @visibleForTesting
  void debugStartLinkWatch() => _startLinkWatch(state.peerId!);

  /// Start holding this call open across network trouble.
  ///
  /// Called once the call goes active; everything before that is call setup and
  /// belongs to the ring timeout. From here the watchdog owns every
  /// network-driven decision, including the one case that ends the call.
  void _startLinkWatch(String peerId) {
    _setupFailure.cancel();
    CaptureChainDelay.reset();
    _linkWatch?.stop();
    _linkWatch = LinkWatchdog(
      label: 'CALL-LINK',
      log: _callLog,
      peerConnection: () => _voiceService?.peerConnection,
      // Same lexicographic convention the rest of the codebase arbitrates glare
      // with, so the two ends do not restart into each other.
      isPolite: shouldInitiateIceRepair(localPeerId, peerId),
      ladder: _service.cameraLadderNow,
      onCameraReading: (reading) =>
          unawaited(_service.noteCameraReading(reading).catchError((_) {})),
      onHealth: (snapshot) =>
          ref.read(callLinkHealthProvider.notifier).set(snapshot),
      onRoute: (route) => ref.read(callMediaRouteProvider.notifier).set(route),
      onDelay: (delay) => ref.read(callNetworkDelayProvider.notifier).set(delay),
      onRecoverLink: _restartMediaSession,
      onApplyRung: (rung) => _service.applyVideoRung(rung),
      // A recovery after an ICE restart can rebuild the transport without any SDP
      // completing, the one case the ufrag detector cannot see.
      onTransportRebuilt: () =>
          unawaited(_service.healSframeAfterTransportRebuild()),
      // An ICE restart is only half a recovery: the offer carrying the fresh
      // credentials rides the relay, so with our link down there is nothing to gain.
      canSignal: () =>
          ref.read(connectionStatusProvider).relayStatus ==
          RelayConnectionStatus.connected,
      onGiveUp: () => unawaited(_endCallForLinkLoss('hold-open window spent')),
    )..start();
  }

  /// Rebuild this call's media session from scratch, keeping the call alive.
  ///
  /// NOT an in-place `restartIce()`: that recovers the transport and destroys
  /// SFrame with it, leaving cryptors bound to a transport that no longer
  /// exists, and four separate repair approaches never produced working audio.
  /// A fresh peer connection fixes both at once and is the same path call
  /// setup already takes; the call id, SFrame key and UI state all survive.
  /// Rebuilds the live call's media session as a lost link would; the fleet
  /// probe's `call_rebuild` op, since no test may cut a real network.
  @visibleForTesting
  Future<void> debugRebuildMediaSession() => _restartMediaSession();

  /// [trustMoved]: a trust move asks for it, which a rebuild that just began
  /// does not answer (it may have read the old verdict).
  Future<void> _restartMediaSession({bool trustMoved = false}) async {
    final peerId = state.peerId;
    final callId = state.callId;
    if (peerId == null || callId == null) return;
    if (state.status != CallStatus.active) return;
    if (_mediaRestartInFlight) {
      if (trustMoved) _legTrustPending = true;
      return;
    }
    if (_mediaRestartRecentlyStarted && !trustMoved) {
      _callLog('[HOLLOW-CALL] A media rebuild is already under way — standing '
          'down rather than crossing it');
      return;
    }
    _mediaRestartInFlight = true;
    _mediaRestartAt = DateTime.now();
    try {
      _callLog('[HOLLOW-CALL] Rebuilding the media session for call=$callId');
      // Tell the peer FIRST: it tears its own connection down, so the offer below
      // lands on its initial-offer path.
      _sendSignal(peerId, 'media_restart', callId);
      _shareLegsFollowRebuild(ours: true);

      _claimVideoRestore();
      _mediaRebuilding = true;
      state = state.copyWith(isVideoEnabled: false, remoteVideoEnabled: false);
      // Fresh transport, fresh budget, and no stale rung to re-apply.
      _linkWatch?.noteConnectionRebuilt();
      _dropRenegDue();

      // Audio-only, exactly like call setup; the camera returns via addTrack.
      final sdp = await _service.createOffer(peerId, callId);
      if (!await _mediaKept(callId)) return;

      final keyHex = state.sframeKey;
      if (keyHex.isNotEmpty) {
        final keyBytes = _hexToBytes(keyHex);
        await _service.setSframeKey(peerId, keyBytes);
        keyBytes.fillRange(0, keyBytes.length, 0);
      }

      _sendSignal(peerId, 'sdp_offer',
          jsonEncode({'call_id': callId, 'sdp': sdp}));
      _callLog('[HOLLOW-CALL] Media rebuild offer sent');
    } catch (e) {
      _callLog('[HOLLOW-CALL] Media rebuild failed: $e');
    } finally {
      _mediaRestartInFlight = false;
    }
  }

  /// The peer's description opened more media sections than the cap
  /// (HOL-SEC-274) and was never applied, refused by the node or the voice
  /// service. A 0.14.x friend grows a section per mic re-capture, so the media
  /// session is rebuilt (a fresh connection has a few), spaced out.
  void _onSdpOverCap() {
    _callLog('[HOLLOW-SECURITY] A description over the media section cap was '
        'not applied; rebuilding the media session');
    _spacedMediaRebuild();
  }

  /// Media rebuilds the peer's input called for, one per growing interval,
  /// so a hostile peer cannot loop them; one held back runs once it may.
  final RebuildBackoff _forcedRebuilds = RebuildBackoff();
  Timer? _forcedRebuildRetry;

  void _spacedMediaRebuild() {
    if (state.status != CallStatus.active || _forcedRebuildRetry != null) {
      return;
    }
    // A rebuild under way would refuse this one: wait it out unspent.
    final wait = _mediaRestartInFlight
        ? mediaRestartWindow
        : _mediaRestartLeft ?? _forcedRebuilds.admit('call');
    if (wait == Duration.zero) {
      unawaited(_restartMediaSession());
      return;
    }
    _forcedRebuildRetry = Timer(wait, () {
      _forcedRebuildRetry = null;
      _spacedMediaRebuild();
    });
  }

  /// The peer is rebuilding the media session. Tear ours down so the offer
  /// that follows is handled as an initial one.
  Future<void> _handleMediaRestart(String peerId, String callId) async {
    if (state.callId != callId) return;
    // Their rebuild owns the window now, so ours stands down.
    _mediaRestartAt = DateTime.now();
    _callLog('[HOLLOW-CALL] Peer is rebuilding the media session — dropping '
        'our side so the next offer is treated as a fresh one');
    _claimVideoRestore();
    _mediaRebuilding = true;
    state = state.copyWith(isVideoEnabled: false, remoteVideoEnabled: false);
    _linkWatch?.noteConnectionRebuilt();
    _dropRenegDue();
    _shareLegsFollowRebuild(ours: false);
    // Assigned BEFORE the await so a fast-following offer can see it.
    _pendingMediaRestart = _service.endForRebuild(callId);
    await _pendingMediaRestart;
  }

  /// Put back what a fresh peer connection does not carry over. Called once
  /// the rebuilt session is connected.
  void _restoreAfterMediaRestart() {
    _mediaRebuilding = false;
    // Through the tx gate, not a bare setMuted: mute is one of three things that
    // silence the mic, and deafen and PTT have to come back with it. `force`
    // because the rebuild replaced the capture track behind the cached flag.
    _applyTxGate(force: true);
    _rebuildStaleShareLegs();
    if (!_restoreVideoAfterRestart && !_cameraWaits) return;
    _restoreVideoAfterRestart = false;
    final peerId = state.peerId;
    if (peerId == null) return;
    // Both ends restore their own camera onto the same fresh connection, and each
    // restore is a renegotiation: stagger them the way call-start does.
    final delayMs = _cameraAutoEnableDelayMs(peerId);
    _callLog('[HOLLOW-CALL] Restoring camera after the media rebuild '
        'in ${delayMs}ms');
    unawaited(Future<void>.delayed(Duration(milliseconds: delayMs), () {
      if (state.status != CallStatus.active) return;
      if (_cameraWaits) {
        unawaited(_bringCameraBack());
        return;
      }
      if (state.isVideoEnabled || _cameraPressed == false) {
        _callLog('[HOLLOW-CALL] Camera already back on, or turned off by its '
            'person: restore not needed');
        return;
      }
      _setVideo(true);
    }));
  }

  /// How long to wait before auto-enabling the camera. Both offers crossing is
  /// textbook renegotiation glare: one is never processed and video ends up
  /// one-way, so the polite peer (lower peer_id) goes first.
  int _cameraAutoEnableDelayMs(String peerId) =>
      localPeerId.compareTo(peerId) < 0 ? 300 : 1500;

  /// The watchdog giving up on the link, for tests that have no live link.
  @visibleForTesting
  Future<void> debugLinkGaveOut(String reason) => _endCallForLinkLoss(reason);

  /// End the call because the link is genuinely gone.
  ///
  /// The ONLY path from a network problem to a hangup; everything short of this
  /// holds the call open instead.
  Future<void> _endCallForLinkLoss(String reason) async {
    if (state.status != CallStatus.active &&
        state.status != CallStatus.connecting) {
      return;
    }
    // An end already under way (our hang-up, theirs) owns the teardown: it
    // closes at once, never lingers, and keeps its own cause.
    if (_ending != null) {
      _callLog('[HOLLOW-CALL] Link gave out ($reason) during an end: '
          'leaving it to that end');
      return;
    }
    _callLog('[HOLLOW-CALL] Ending call: $reason');
    // A live call's surfaces stay a few seconds to say the link went, set
    // before the teardown so they never blink out first.
    final lostCallId = state.callId;
    final lostPeer = state.peerId;
    if (state.status == CallStatus.active &&
        lostCallId != null &&
        lostPeer != null) {
      ref.read(lostCallProvider.notifier).show(
          callId: lostCallId,
          peerMaster: ref.read(deviceLinkProvider).identityOf(lostPeer));
    }
    // With the relay unreachable the `end` below is dropped before it leaves.
    final peerId = state.peerId;
    final callId = state.callId;
    if (peerId != null &&
        callId != null &&
        ref.read(connectionStatusProvider).relayStatus !=
            RelayConnectionStatus.connected) {
      _undeliveredEnd = (peerId: peerId, callId: callId);
      _callLog('[HOLLOW-CALL] Relay is down — holding the hangup for $peerId '
          'until it is back');
    }
    // The FULL teardown, not just a state reset: the path this replaced left the
    // peer connection, mic and camera running, and an undisposed PC costs about
    // 200 MB per session (`feedback_webrtc_close_dispose_eventchannel`).
    await _hangUp(CallEndCause.linkLost);
    // AFTER the teardown, or the toast rides an overlay that is about to be
    // rebuilt (`feedback_toast_from_nonwidget_overlaystate`).
    _showToast(ref.read(iceConfigProvider.notifier).hasTurnCredentials
        ? 'The connection was lost and the call ended.'
        : 'The call could not connect. This relay has no TURN server, so '
            'calls need a direct route between you.');
  }

  /// One-shot "direct whenever direct is possible" repair for the call PC.
  ///
  /// libwebrtc nominates whichever candidate pair completes first, and TURN's
  /// pre-warmed allocation often wins by a single RTT on a path where direct
  /// would work; ICE never migrates on its own afterwards. Never under "Always
  /// relay calls" (a deliberate privacy choice); ONE attempt per call; only in
  /// a QUIESCENT window; only the polite side initiates.
  void _scheduleIceRepair(String peerId, {int attempt = 0}) {
    if (_iceRepairDone) return;
    if (legRelayOnly(peerId)) return;
    if (!shouldInitiateIceRepair(localPeerId, peerId)) {
      // The other side owns the attempt; we just answer its offer.
      _iceRepairDone = true;
      return;
    }
    _iceRepairTimer?.cancel();
    _iceRepairTimer = Timer(
      attempt == 0 ? const Duration(seconds: 10) : const Duration(seconds: 5),
      () async {
        _iceRepairTimer = null;
        if (_iceRepairDone) return;
        if (state.status != CallStatus.active || state.peerId != peerId) return;
        final pc = _service.peerConnection;
        if (pc == null) return;

        // Quiescent window only: an ICE restart is a renegotiation trigger, and
        // firing one into an in-flight negotiation is the glare case.
        if (_renegotiationInProgress || _queuedRenegOfferPeer != null) {
          if (attempt < 5) {
            _scheduleIceRepair(peerId, attempt: attempt + 1);
          } else {
            _callLog('[HOLLOW-ICE-REPAIR] never found a quiet window — '
                'accepting the relayed pair');
            _iceRepairDone = true;
          }
          return;
        }

        final verdict = await assessIceRepair(pc);
        if (verdict == null) return;
        if (!verdict.shouldRepair) {
          // Either already direct, or no direct pair on offer (symmetric NAT).
          _iceRepairDone = true;
          return;
        }

        _iceRepairDone = true; // one attempt, whatever happens next
        _callLog('[HOLLOW-ICE-REPAIR] relayed pair with direct candidates on '
            'both sides (${verdict.detail}) — restarting ICE');
        if (!await restartIceOn(pc)) return;
        await _sendDeviceSwitchReneg('ice-repair');

        // A retry ladder: the pair does not read back succeeded the instant connected.
        final after = await probeIceRoute(() => _service.peerConnection);
        _callLog(after == null
            ? '[HOLLOW-ICE-REPAIR] post-restart route unknown'
            : after.isDirect
                ? '[HOLLOW-ICE-REPAIR] repaired to direct: $after'
                : '[HOLLOW-ICE-REPAIR] still relayed after restart: $after');
      },
    );
  }

  /// Ensure audio device preferences are loaded from SQLCipher before a call:
  /// on first launch the async providers may not have completed yet.
  Future<void> _ensureDevicePreferences() async {
    try {
      final input = await ref.read(audioInputDeviceProvider.future);
      final output = await ref.read(audioOutputDeviceProvider.future);
      _voiceService?.preferredAudioInputDeviceId = input;
      _voiceService?.preferredAudioOutputDeviceId = output;

      final quality = await ref.read(audioQualityProvider.future);
      _voiceService?.opusBitrate = quality.bitrate;
      _voiceService?.opusStereo = quality.stereo;

    } catch (_) {}
  }

  /// Set the remote peer's audio volume (how loud you hear them).
  Future<void> setRemoteVolume(double volume) async {
    _lastRemoteVolume = volume;
    if (state.isDeafened) return; // applied on un-deafen
    await _service.setRemoteAudioVolume(volume);
  }

  /// A DM call and a server voice channel must never run at the same time
  /// (issue #49): the session the user just chose wins, so leave the channel first.
  Future<void> _leaveVoiceChannelIfActive(HostMeetingChoice hostMeeting) async {
    if (!ref.read(voiceChannelProvider).inVoiceSession) return;
    _callLog('[HOLLOW-CALL] Leaving voice channel before DM call');
    try {
      await leaveVoiceForDmCall(ref.read, hostMeeting: hostMeeting);
    } catch (e) {
      _callLog('[HOLLOW-CALL] Failed to leave voice channel before call: $e');
    }
  }

  /// Start an outgoing call to a peer. [hostMeeting] is what the person chose
  /// for a meeting they host, asked before the call.
  Future<void> startCall(String peerId,
      {bool withVideo = false,
      HostMeetingChoice hostMeeting = HostMeetingChoice.stepOut}) async {
    if (state.status != CallStatus.idle || _blockedElsewhere()) return;
    if (_isBlocked(peerId)) {
      _callLog('[HOLLOW-CALL] Refused a call to a blocked peer');
      return;
    }
    // The relay socket stops backing off while a call is live, so a blip recovers
    // in about a second. Taken at the START: the invite and accept ride it too.
    RealtimeSessionFlag.acquire('dm-call');
    if (state.status != CallStatus.idle) return;
    unawaited(_readStartRoute());
    // Android call audio is held from here (the person is on screen, so the
    // mic service may start) to `_cleanup()`, across a room's leave and any
    // media rebuild.
    CallAudioHold.acquire('dm-call');

    await _leaveVoiceChannelIfActive(hostMeeting);
    // The leave awaited real teardown; an incoming invite may have started ringing.
    if (state.status != CallStatus.idle) return;

    final callId = _generateCallId();
    final sframeKey = _generateSframeKey();
    // File-visible breadcrumb: debugPrint never reaches hollow_debug.log.
    _callLog('[HOLLOW-CALL] Starting ${withVideo ? 'video' : 'voice'} call '
        'to $peerId call=$callId');
    CallSetupTrace.begin(callId: callId, outgoing: true);
    _legDevice = null;
    state = CallState(
      status: CallStatus.ringing,
      peerId: peerId,
      callId: callId,
      direction: CallDirection.outgoing,
      isVideoCall: withVideo,
      // Do NOT preset isVideoEnabled: the camera is only captured by the
      // post-connect auto-toggle, whose `!state.isVideoEnabled` guard this would skip.
      isVideoEnabled: false,
      sframeKey: sframeKey,
    );
    _ringStartedAt = DateTime.now();
    _endCause = null;
    _lastEndCause = null;

    // Ringback (#55): every path out of "ringing" stops it, the accept below and
    // `_cleanup()` for reject / busy / timeout / hang-up.
    SoundService.instance.startRingback();

    final payload = jsonEncode({
      'call_id': callId,
      'video': withVideo,
      'sframe_key': sframeKey,
    });
    _sendSignal(peerId, 'invite', payload);

    _ringTimer?.cancel();
    _ringTimer = Timer(const Duration(seconds: 30), () async {
      if (state.status == CallStatus.ringing &&
          state.direction == CallDirection.outgoing) {
        _callLog('[HOLLOW-CALL] Ring timeout — no response from $peerId '
            '(call=$callId)');
        await _endOnce(CallEndCause.ringTimeout, () {
          _sendSignal(peerId, 'end', callId);
          return _cleanup();
        });
      }
    });

    // The call will open the mic once they answer; listening stops now.
    await _yieldOverlayMic();
  }

  /// Stops listening for the overlay and waits for the mic to be free. Every
  /// way out of a call ends in `_cleanup`, which hands it back; a call that
  /// already ended while this waited hands it back here.
  Future<void> _yieldOverlayMic() async {
    await overlayMic.yieldToCall(OverlayMicHold.dmCall);
    if (state.status == CallStatus.idle) {
      overlayMic.release(OverlayMicHold.dmCall);
    }
  }

  /// Accept an incoming call; [hostMeeting] as for [startCall].
  Future<void> acceptCall(
      {HostMeetingChoice hostMeeting = HostMeetingChoice.stepOut}) async {
    if (_blockedElsewhere()) return;
    // Same relay back-off suppression as startCall: the accept rides that socket.
    RealtimeSessionFlag.acquire('dm-call');
    if (state.status != CallStatus.ringing ||
        state.direction != CallDirection.incoming) {
      return;
    }

    final peerId = state.peerId!;
    final callId = state.callId!;
    unawaited(_readStartRoute());

    _ringTimer?.cancel();
    // Everything before this was the user deciding; machine time starts here.
    CallSetupTrace.markCurrent(CallSetupTrace.kAccept);
    state = state.copyWith(status: CallStatus.connecting);
    // Held before the room lets go, so nothing empties call audio until the
    // caller's offer brings the call's own mic and connection.
    CallAudioHold.acquire('dm-call');

    // Leave any voice channel before the call media comes up (issue #49).
    await _leaveVoiceChannelIfActive(hostMeeting);
    await _yieldOverlayMic();
    // The caller may have hung up while the channel tore down.
    if (state.status != CallStatus.connecting || state.callId != callId) {
      return;
    }

    final acceptPayload = jsonEncode({
      'call_id': callId,
      'sframe_key': state.sframeKey,
    });
    _sendSignal(peerId, 'accept', acceptPayload);
  }

  /// Reject an incoming call.
  Future<void> rejectCall() => _decline(CallEndCause.localDecline);

  Future<void> _decline(CallEndCause cause) async {
    if (state.status != CallStatus.ringing ||
        state.direction != CallDirection.incoming) {
      return;
    }
    final peerId = state.peerId!;
    final callId = state.callId!;
    await _endOnce(cause, () {
      _sendSignal(peerId, 'reject', callId);
      return _cleanup();
    });
  }

  /// End the current call (active or ringing).
  Future<void> endCall() => _hangUp(CallEndCause.localHangup);

  Future<void> _hangUp(CallEndCause cause) async {
    if (state.status == CallStatus.idle) return;
    await _endOnce(cause, () async {
      final peerId = state.peerId;
      final callId = state.callId;
      if (peerId != null && callId != null) {
        _sendSignal(peerId, 'end', callId);
      }

      await _closeShareLeg(_takeOutgoingScreenShare());
      await _closeWatchedLeg(_takeIncomingScreenShare());

      await _service.endCall();
      await _cleanup();
    });
  }

  // Push-to-talk transmit gate (issue #38). PTT flags live OUTSIDE CallState
  // (no rebuild per key edge, no audio_state fan per press). state.isMuted is
  // the USER's intent, so the service's isMuted is no longer read back into it.
  bool _pttMode = false;
  bool _pttTransmit = false;

  bool get _txGated =>
      state.isMuted || state.isDeafened || (_pttMode && !_pttTransmit);

  /// Whether the mic is gated off right now (mute, deafen, push-to-talk).
  @visibleForTesting
  bool get debugTxGated => _txGated;

  void _applyTxGate({bool force = false}) {
    final gated = _txGated;
    if (_pttMode && state.status == CallStatus.active) {
      _callLog('[HOLLOW-HOTKEY] DM tx gate: gated=$gated '
          '(muted=${state.isMuted} deafened=${state.isDeafened} '
          'held=$_pttTransmit)');
    }
    _service.setMuted(gated, force: force);
  }

  /// Hotkey layer: PTT key edge (true = held). Idempotent.
  void setPttTransmit(bool active) {
    if (_pttTransmit == active) return;
    _pttTransmit = active;
    if (state.status == CallStatus.active) {
      _callLog('[HOLLOW-HOTKEY] DM PTT transmit=$active '
          '(mode=$_pttMode muted=${state.isMuted})');
      _applyTxGate();
    }
  }

  /// Hotkey layer: voice input mode changed (true = push-to-talk).
  void setVoiceInputMode(bool ptt) {
    if (_pttMode == ptt) return;
    _pttMode = ptt;
    _pttTransmit = false;
    if (state.status == CallStatus.active) _applyTxGate();
  }

  /// The mic before the current deafen ([MuteDeafen]); read only while deafened.
  bool _mutedBeforeDeafen = false;

  MuteDeafen get _micModel => MuteDeafen(
      muted: state.isMuted,
      deafened: state.isDeafened,
      mutedBeforeDeafen: _mutedBeforeDeafen);

  /// While deafened this unmutes AND undeafens (#154, [MuteDeafen]).
  void toggleMute() {
    if (state.status != CallStatus.active) return;
    _setMic(_micModel.tapMute());
  }

  /// Deafen silences the remote peer and mutes our mic; undeafen gives back
  /// the mic from before the deafen ([MuteDeafen]).
  void toggleDeafen() {
    if (state.status != CallStatus.active) return;
    _setMic(_micModel.tapDeafen());
  }

  void _setMic(MuteDeafen next) {
    SoundService.instance.play(HollowSound.toggle, duringCall: true);
    if (next.deafened != state.isDeafened) {
      unawaited(_service
          .setRemoteAudioVolume(next.deafened ? 0.0 : _lastRemoteVolume)
          .catchError((_) {}));
    }
    _mutedBeforeDeafen = next.mutedBeforeDeafen;
    state = state.copyWith(isMuted: next.muted, isDeafened: next.deafened);
    _applyTxGate();
    _sendAudioState();
  }

  /// Tell the remote peer our mute/deafen state so their UI can show badges.
  void _sendAudioState() {
    final peerId = state.peerId;
    final callId = state.callId;
    if (peerId == null || callId == null) return;
    _sendSignal(
        peerId,
        'audio_state',
        jsonEncode({
          'call_id': callId,
          'muted': state.isMuted,
          'deafened': state.isDeafened,
        }));
  }

  /// "Start calls on the speaker" as read when this call started; null = the
  /// store could not answer, so the default applies.
  bool? _startOnSpeaker;

  /// This call reached media, so its teardown may reset the route it set.
  bool _ownsRoute = false;

  /// Whether this call has set the route; a voice room's leave must not reset
  /// it under the call (a bare ring owns nothing).
  bool get ownsRoute => _ownsRoute;

  /// The start-route read in flight, its generation, and whether it landed.
  Future<void>? _startRouteRead;
  int _startRouteGen = 0;
  bool _startRouteLanded = false;

  /// The person (or the camera) chose a route after the start route applied.
  bool _routeChosen = false;

  /// Read at call start, never at build: the first frame builds this notifier
  /// before the message store opens, and a failed read would otherwise stick
  /// for the whole process.
  Future<void> _readStartRoute() {
    final gen = ++_startRouteGen;
    _startOnSpeaker = null;
    _startRouteLanded = false;
    return _startRouteRead = () async {
      bool? read;
      try {
        if (ref.read(startCallsOnSpeakerProvider).hasError) {
          ref.invalidate(startCallsOnSpeakerProvider);
        }
        read = await ref
            .read(startCallsOnSpeakerProvider.future)
            .timeout(const Duration(seconds: 2));
      } catch (_) {}
      if (gen != _startRouteGen) return;
      _startOnSpeaker = read;
      _startRouteLanded = true;
    }();
  }

  /// Media connected before the setting answered (a busy store): apply the
  /// stored choice when it lands, unless the call changed or a route was chosen.
  void _applyLateStartRoute() {
    _routeChosen = false;
    final pending = _startRouteRead;
    if (_startRouteLanded || pending == null) return;
    final callId = state.callId;
    unawaited(pending.then((_) {
      final stored = _startOnSpeaker;
      if (state.callId != callId ||
          state.status != CallStatus.active ||
          _routeChosen ||
          stored == null) {
        return;
      }
      _setSpeakerRoute(
          dmCallStartsLoud(video: state.isVideoCall, startOnSpeaker: stored));
    }));
  }

  /// Lets host tests run the phone-only audio route paths.
  @visibleForTesting
  static bool? debugMobileOverride;

  static bool get _isMobile =>
      debugMobileOverride ?? (Platform.isAndroid || Platform.isIOS);

  /// Route audio to the loudspeaker (true) or earpiece (false). Mobile only.
  void _setSpeakerRoute(bool speaker) {
    if (!_isMobile) return;
    state = state.copyWith(isSpeakerOn: speaker);
    unawaited(_applySpeakerRoute(speaker));
  }

  // "Speaker on" means the LOUDEST SENSIBLE route, which with a headset
  // attached is the HEADSET: iOS's port override outranks headphones and drags
  // capture to the built-in mic with it. See [AudioRoutes].
  Future<void> _applySpeakerRoute(bool speaker) async {
    await AudioRoutes.preferLoudRoute(speaker);
    try {
      await ref.read(audioRouteProvider.notifier).refresh();
    } catch (_) {
      // Provider torn down mid-call (hang-up raced the route apply).
    }
  }

  /// Toggle loudspeaker/earpiece during a call. Mobile only.
  void toggleSpeaker() => setSpeaker(!state.isSpeakerOn);

  /// Loudspeaker on or off, as the call notification's Speaker asks: a set,
  /// not a toggle, because hands-free can differ from the route audio is on.
  void setSpeaker(bool on) {
    if (state.status == CallStatus.idle) return;
    _routeChosen = true;
    _setSpeakerRoute(on);
  }

  /// Switch this call to an explicit output route (mobile route sheet).
  Future<void> selectAudioRoute(AudioRoute route) async {
    if (!_isMobile || state.status == CallStatus.idle) return;
    _routeChosen = true;
    // Keep isSpeakerOn meaning "hands-free" for proximity blanking and the row.
    state = state.copyWith(isSpeakerOn: route.kind != AudioRouteKind.earpiece);
    await ref.read(audioRouteProvider.notifier).select(route);
  }

  /// The other way than the camera is shown now.
  @visibleForTesting
  Future<void> toggleVideo() => setVideo(!state.isVideoEnabled);

  /// The person turned the camera on or off. [withoutBlur] = their own press for
  /// no blur in this call.
  Future<void> setVideo(bool on, {bool withoutBlur = false}) async {
    if (state.status != CallStatus.active) return;
    _cameraPressed = on;
    if (!on) _cameraWaitsIn = null;
    await _setVideo(on, withoutBlur: withoutBlur);
  }

  void _followPhone(bool away) {
    _phoneAway = away;
    unawaited((away ? _pauseCamera() : _resumeCamera()).catchError(
        (Object e) => _callLog('[HOLLOW-CALL] Camera with phone '
            '${away ? 'away' : 'back'}: $e')));
  }

  /// The far side hears of it before the camera is closed: that waits for
  /// whatever holds the camera, and their picture of us would stand still. No
  /// press, so [_cameraPressed] stays.
  Future<void> _pauseCamera() async {
    if (cameraComing || state.isVideoEnabled) {
      _cameraWaitsIn = _cameraPressed == false ? null : state.callId;
    }
    final closing = _service.setAway(true);
    final peerId = state.peerId;
    final callId = state.callId;
    if (_cameraWaits && state.isVideoEnabled) {
      state = state.copyWith(isVideoEnabled: false);
      if (peerId != null && callId != null) {
        _sendSignal(peerId, 'video_state',
            jsonEncode({'call_id': callId, 'enabled': false}));
      }
    }
    if (!await closing || state.callId != callId) return;
    _reassertRouteSoon();
    await _sendDeviceSwitchReneg('camera off');
  }

  Future<void> _resumeCamera() async {
    unawaited(_service.setAway(false));
    await _bringCameraBack();
  }

  /// Turns on the camera that waits for the person, and says so when it stays
  /// off.
  Future<void> _bringCameraBack() async {
    if (!_cameraWaits || _phoneAway || _mediaRebuilding) return;
    _cameraWaitsIn = null;
    final callId = state.callId;
    final news = ref.read(cameraBlurNewsProvider.notifier);
    final refused =
        await news.refusedDuring(() => _setVideo(true, byItself: true));
    if (state.callId != callId ||
        !_accepted ||
        state.isVideoEnabled ||
        cameraComing ||
        _cameraPressed == false) {
      return;
    }
    if (_mediaRebuilding) {
      // The connection went from under it.
      _cameraWaitsIn = callId;
      return;
    }
    refused
        ? news.tell(CameraBlurProblem.notStarted)
        : ref.read(cameraStayedOffProvider.notifier).tell();
  }

  /// Sends a plaintext `video_state` so the remote UI updates its layout, AND
  /// renegotiates: `replaceTrack()` alone never fires `onTrack` on the remote
  /// side, so the renderer is never created and the layout stays audio-only.
  ///
  /// [byItself] = the camera of a person who is back: neither a sound nor
  /// another audio route.
  Future<void> _setVideo(bool on,
      {bool withoutBlur = false, bool byItself = false}) async {
    if (state.status != CallStatus.active) return;
    if (on && _phoneAway) {
      _cameraWaitsIn = state.callId;
      return;
    }

    final pressedIn = state.callId;
    final bool enabled;
    if (on) _cameraStarts.add(pressedIn);
    try {
      enabled = await _service.setVideo(on, withoutBlur: withoutBlur);
    } finally {
      if (on) _cameraStarts.remove(pressedIn);
    }
    if (state.callId != pressedIn) return;
    // [_pauseCamera] is behind this start and closes what it opened.
    if (on && _phoneAway) return;
    // Read after the wait: the camera may have ended by itself meanwhile, and
    // the far side was told so.
    final wasEnabled = state.isVideoEnabled;
    state = state.copyWith(
      isVideoEnabled: enabled,
      isFrontCamera: _service.useFrontCamera,
    );

    // Only on a real flip: setVideo returns unchanged state with no camera.
    if (enabled != wasEnabled && !byItself) {
      SoundService.instance.play(HollowSound.toggle, duringCall: true);
    }

    // Camera on mid-call implies hands-off use; off keeps the active route.
    if (enabled &&
        !wasEnabled &&
        !byItself &&
        _isMobile &&
        !state.isSpeakerOn) {
      _routeChosen = true;
      _setSpeakerRoute(true);
    }

    if (enabled != wasEnabled) _reassertRouteSoon();

    final peerId = state.peerId;
    final callId = state.callId;
    if (peerId == null || callId == null) return;

    // Same state back: nothing to communicate.
    if (enabled == wasEnabled) {
      _callLog('[HOLLOW-CALL] setVideo: no-op (enabled=$enabled)');
      return;
    }

    final videoStatePayload = jsonEncode({
      'call_id': callId,
      'enabled': enabled,
    });
    _sendSignal(peerId, 'video_state', videoStatePayload);

    // Avoids glare with an inbound renegotiation or an offer of ours nobody
    // answered yet.
    if (_renegotiationInProgress || !_service.negotiationSettled) {
      _callLog('[HOLLOW-CALL] setVideo: a renegotiation is already '
          'under way, the offer waits for it');
      _renegWhenSettled('camera');
      return;
    }
    _renegotiationInProgress = true;
    try {
      final offerSdp = await _service.createRenegotiationOffer();
      if (offerSdp != null) {
        final offerPayload = jsonEncode({
          'call_id': callId,
          'sdp': offerSdp,
        });
        _sendSignal(peerId, 'sdp_offer', offerPayload);
        _callLog('[HOLLOW-CALL] setVideo: sent renegotiation offer '
            '(enabled=$enabled)');
      }
    } catch (e) {
      _callLog('[HOLLOW-CALL] setVideo: renegotiation failed: $e');
    } finally {
      _renegotiationInProgress = false;
    }
  }

  /// Any camera flip restarts the platform audio unit (iOS VPIO especially) and
  /// can drop the active route: re-assert once the renegotiation settles.
  void _reassertRouteSoon() {
    if (!_isMobile) return;
    Future.delayed(const Duration(milliseconds: 1200), () {
      if (state.status == CallStatus.active) {
        _setSpeakerRoute(state.isSpeakerOn);
      }
    });
  }

  /// Switch between front and back camera.
  Future<void> switchCamera() async {
    if (state.status != CallStatus.active || !state.isVideoEnabled) return;
    final front = await _service.switchCamera();
    state = state.copyWith(isFrontCamera: front);
  }

  /// Start screen sharing via a dedicated RTCPeerConnection.
  Future<void> startScreenShare({
    required String sourceId,
    required int width,
    required int height,
    required int fps,
    bool shareAudio = false,
    int pid = 0,
    int windowHwnd = 0,
    ScreenContentProfile profile = ScreenContentProfile.motion,
  }) async {
    if (state.status != CallStatus.active ||
        state.isScreenSharing ||
        _dmShareStarting) {
      return;
    }

    final peerId = state.peerId!;
    final callId = state.callId!;

    // Opt-in watching (issue #38): capture + preview start NOW (provider-owned,
    // so the sharer sees their screen), but no offer until the peer presses Watch.
    _dmShareMaxWidth = width;
    _dmShareMaxHeight = height;
    _dmShareFps = fps;
    _dmShareAudio = shareAudio;
    _dmSoundGivenUp = false;
    _dmSharePid = pid;
    _dmShareHwnd = windowHwnd;
    _dmShareProfile = profile;

    // The picker is up across these awaits: a hang-up or stop meanwhile owns
    // the share, and the capture opened for it is closed, never kept.
    final gen = ++_dmShareGen;
    bool lost() =>
        gen != _dmShareGen ||
        state.callId != callId ||
        state.status != CallStatus.active;
    _dmShareStarting = true;
    MediaStream? capture;
    RTCVideoRenderer? preview;
    try {
      capture = await ShareCapture.open(
          sourceId: sourceId,
          width: width,
          height: height,
          fps: fps);
      if (lost()) return;
      preview = ShareCapture.newPreview();
      await preview.initialize();
      preview.srcObject = capture;
      if (lost()) return;
      _dmScreenStream = capture;
      _dmScreenPreviewRenderer = preview;
      capture = null;
      preview = null;
      _dmShareStarting = false;

      final qualityLabel = shareQualityLabel(width, height, fps);
      state = state.copyWith(
        isScreenSharing: true,
        screenShareLabel: qualityLabel,
        peerWatchingMyShare: _dmPeerWantsShare,
      );
      SoundService.instance.play(HollowSound.joinStream, duringCall: true);

      // Freeze the mic servo so speaker bleed can't re-calibrate the trim.
      if (shareAudio) {
        ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.dmCall, true);
      }

      _sendSignal(peerId, 'screen_state',
          jsonEncode({'call_id': callId, 'enabled': true, 'quality': qualityLabel}));

      _startDmScreenTrackPoller();

      // Peer already asked to watch (re-share while their view stayed open).
      if (_dmPeerWantsShare) {
        await _sendDmScreenOffer();
      }
    } catch (e) {
      _callLog('[HOLLOW-CALL] Failed to start screen share: $e');
      // Read before the teardown, which moves the share generation on.
      final ended = lost();
      ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.dmCall, false);
      await _disarmVoiceRedirect();
      await _teardownDmShareCapture();
      state = state.copyWith(
          isScreenSharing: false, clearScreenShareLabel: true);
      // The caller tells the person; a call that already ended has nothing to say.
      if (!ended) rethrow;
    } finally {
      _dmShareStarting = false;
      await ShareCapture.close(capture, preview);
    }
  }

  /// Send the (deferred) screen share offer to the peer — only ever called
  /// once they opted in via screen_watch{want:true} (issue #38).
  Future<void> _sendDmScreenOffer() async {
    if (state.status != CallStatus.active) return;
    final peerId = state.peerId!;
    final callId = state.callId!;
    if (!_dmShareWanted(callId)) return;
    final iceConfig = legIceConfig(peerId);

    // Close any prior outgoing share first, or its PC + thread-set is orphaned.
    await _closeShareLeg(_takeOutgoingScreenShare());
    // Meanwhile another offer may have built the leg, or the share or its
    // watch ended: a leg put here now would never be closed.
    if (_outgoingScreenShare != null || !_dmShareWanted(callId)) {
      return _releaseDmRedirect();
    }

    final leg = debugDmShareLegFactory?.call() ??
        ScreenShareService(
          localPeerId: localPeerId,
          iceServers: iceConfig,
        );
    _outgoingScreenShare = leg;
    _dmLegInBuild = leg;
    // An unwatch, stop, hang-up or newer offer took the share meanwhile.
    bool lost() => !identical(leg, _outgoingScreenShare);

    // The leg gathers while it is sealed, and up to 0.15.2 a viewer drops what
    // comes before the offer: over the relay it then never reaches us.
    final gathered = <RTCIceCandidate>[];
    var offerSent = false;
    void sendIce(RTCIceCandidate candidate) {
      if (!offerSent) return gathered.add(candidate);
      _sendSignal(peerId, 'screen_ice', jsonEncode({
        'call_id': callId,
        'candidate': candidate.candidate,
        'sdpMid': candidate.sdpMid,
        'sdpMLineIndex': candidate.sdpMLineIndex,
        'role': 'offerer',
      }));
    }

    leg.onIceCandidate = sendIce;

    leg.onSoftwareEncoder = (_) {
      if (!lost()) _onShareEncodedInSoftware(leg, peerId, callId);
    };

    leg.onSoundRefused = () {
      if (lost()) return;
      unawaited(() async {
        await _dmCapturing(() async => _shareLegSounds[leg]?.stop());
        await _startDmShareAudio(leg, peerId, callId);
      }().catchError((Object _) {}));
    };

    Future<void> drop() async {
      if (identical(leg, _dmLegInBuild)) _dmLegInBuild = null;
      await _closeShareLeg(leg);
      await _releaseDmRedirect();
    }

    try {
      // Clamp the share quality to what the peer's display can show.
      final (effMaxW, effMaxH) = _dmEffectiveCap();
      final sound = await _openDmShareSound(leg);
      if (lost()) return await drop();
      var shown = _dmScreenStream!;
      final offerSdp = await leg.createOfferFromStream(
        shown,
        maxWidth: effMaxW,
        maxHeight: effMaxH,
        fps: _dmShareFps,
        profile: _dmShareProfile,
        sound: sound?.track,
      );
      if (lost()) return await drop();
      final sealed = await _sealShareLeg(leg, peerId);
      if (lost()) return await drop();
      if (sealed == null ||
          (leg.carriesSound && !sealed.contains(kShareSoundKind))) {
        throw StateError('the share leg could not be sealed');
      }

      // The share may have changed source at any step so far, and the switch
      // leaves a leg in build alone: neither the old picture nor the old sound
      // may leave, nor a redirect armed for it stay.
      while (true) {
        final now = _dmScreenStream;
        if (now != null && !identical(now, shown)) {
          shown = now;
          await leg.replaceCaptureStream(now);
        } else if (sound != null && sound.capture != _dmSoundCapture) {
          if (!await _moveDmSound(leg, sound) && !lost()) {
            // Closes this leg and offers another without the track.
            return _giveUpDmSound(leg);
          }
        } else if (_dmRedirectDone) {
          await _releaseDmRedirect();
        } else {
          break;
        }
        if (lost()) return await drop();
      }

      // The offer names what this leg seals, so a marking viewer opens exactly
      // that; a 0.15.0 viewer ignores the session name and opens as it did.
      _shareLegOffers[leg] = shareSdpSessionId(offerSdp);
      _answersPredateOurRebuild = false;
      _sendSignal(
          peerId,
          'screen_offer',
          jsonEncode(
              {'call_id': callId, 'sdp': markShareSeals(offerSdp, sealed)}));
      offerSent = true;
      _dmLegInBuild = null;
      gathered.forEach(sendIce);

      if (!leg.carriesSound) await _startDmShareAudio(leg, peerId, callId);
    } catch (e) {
      debugPrint('[HOLLOW-CALL] Failed to send screen share offer: $e');
      if (identical(leg, _outgoingScreenShare)) _outgoingScreenShare = null;
      await drop();
    }
  }

  /// [leg]'s sound track, its capture running, when the peer takes one and the
  /// leg will seal it. Null: the sound goes over the data channel.
  Future<ShareSound?> _openDmShareSound(ScreenShareService leg) async {
    if (!_dmShareAudio ||
        !_dmViewerTakesTrack ||
        _dmSoundGivenUp ||
        !ShareSoundSupport.canSend ||
        state.sframeKey.isEmpty) {
      return null;
    }
    bool lost() => !identical(leg, _outgoingScreenShare);
    await _armDmRedirect();
    if (lost()) return null;
    final sound =
        await _dmCapturing(() => ShareSound.open(_dmSoundCapture));
    if (sound == null) return null;
    // Closing the leg ends it, also when the leg went while it opened.
    _shareLegSounds[leg] = sound;
    _dmSounds.add(sound);
    if (lost() || !sound.live) return null;
    if (sound.capture != _dmSoundCapture && !await _moveDmSound(leg, sound)) {
      return null;
    }
    sound.onLost = () => _giveUpDmSound(leg);
    return sound;
  }

  /// Puts [sound] on the source the share shows now: the old one is quiet
  /// before the redirect goes, and the redirect is up before a whole screen is
  /// captured. False when [leg] went meanwhile or the new source has no sound.
  Future<bool> _moveDmSound(ScreenShareService leg, ShareSound sound) async {
    bool lost() => !identical(leg, _outgoingScreenShare);
    await _dmCapturing(sound.stop);
    await _releaseDmRedirect();
    if (lost()) return false;
    await _armDmRedirect();
    if (lost()) return false;
    return await _dmCapturing(() => sound.play(_dmSoundCapture)) && !lost();
  }

  /// Every sound track of our share not yet given back. Stop sharing and the end
  /// of the call end them all, whatever leg they were opened for.
  final Set<ShareSound> _dmSounds = {};

  /// Our leg whose offer has not left yet. It takes the share's current source
  /// by itself before it does.
  ScreenShareService? _dmLegInBuild;

  /// Set while Stop sharing runs, which ends before the state says so: a watch
  /// that comes meanwhile gets no leg.
  bool _dmShareStopping = false;

  /// Whether a leg for our share may be built now.
  bool _dmShareWanted(String callId) =>
      _mayBuildMedia(callId) &&
      state.isScreenSharing &&
      !_dmShareStopping &&
      _dmPeerWantsShare &&
      _dmScreenStream != null;

  /// Captures starting or stopping now.
  int _dmCaptureSteps = 0;

  /// Runs [step], which starts or stops a capture of our share's sound; the
  /// voice redirect stays armed meanwhile.
  Future<T> _dmCapturing<T>(Future<T> Function() step) async {
    _dmCaptureSteps++;
    try {
      return await step();
    } finally {
      _dmCaptureSteps--;
    }
  }

  /// Whether an armed voice redirect may go: our share no longer wants it and
  /// nothing captures the whole computer any more, else the call's voices would
  /// leave inside it.
  bool get _dmRedirectDone =>
      _voiceRedirectActive &&
      _dmCaptureSteps == 0 &&
      !_dmShareWantsRedirect() &&
      !_dmSounds.any((s) => s.live && (s.capture?.wholeComputer ?? false));

  /// Disarms the voice redirect when it is done. Whoever ends a capture of our
  /// share asks, so the last one to end finds it so.
  Future<void> _releaseDmRedirect() async {
    if (_dmRedirectDone) await _disarmVoiceRedirect();
  }

  /// Only a whole screen leaves the redirect's child out, so a window's capture
  /// stays the same one when the redirect goes.
  ShareSoundCapture get _dmSoundCapture {
    final source =
        ShareSoundCapture(pid: _dmSharePid, windowHwnd: _dmShareHwnd);
    return source.wholeComputer && _voiceRedirectActive
        ? ShareSoundCapture(excludePid: _dmExcludePid)
        : source;
  }

  /// The sound track of [leg] is silent for good: the share is offered again
  /// without one, which tells the peer to take the sound over the data channel.
  void _giveUpDmSound(ScreenShareService leg) {
    if (!identical(leg, _outgoingScreenShare)) return;
    _dmSoundGivenUp = true;
    _callLog('[HOLLOW-AU-SCREEN] The share\'s sound track ended; offering the '
        'share again without it');
    unawaited(_sendDmScreenOffer().catchError((Object _) {}));
  }

  /// A phone encodes our share in software: it goes to
  /// [PhoneShareRate.steady] until it ends, re-offers and re-watches included.
  void _onShareEncodedInSoftware(
      ScreenShareService leg, String peerId, String callId) {
    if (!state.isScreenSharing || _dmShareFps <= PhoneShareRate.steady) return;
    final fps = _dmShareFps = PhoneShareRate.steady;
    _callLog('[HOLLOW-CALL] Software encoder: the share drops to $fps fps');
    unawaited(leg.limitFps(fps).catchError((_) => false));
    final label = shareQualityLabel(_dmShareMaxWidth, _dmShareMaxHeight, fps);
    state = state.copyWith(screenShareLabel: label);
    _sendSignal(peerId, 'screen_state',
        jsonEncode({'call_id': callId, 'enabled': true, 'quality': label}));
  }

  /// Takes our outgoing DM share leg for the caller to close. Taken BEFORE
  /// the close: a share-audio start resuming during it must not find the leg
  /// current, or its capture would start on a closed leg.
  ScreenShareService? _takeOutgoingScreenShare() {
    final leg = _outgoingScreenShare;
    _outgoingScreenShare = null;
    _shareTxState = null;
    return leg;
  }

  /// The incoming mirror of [_takeOutgoingScreenShare].
  ScreenShareService? _takeIncomingScreenShare() {
    final leg = _incomingScreenShare;
    _incomingScreenShare = null;
    _shareRxState = null;
    _cancelDecryptTimers();
    return leg;
  }

  /// Test seams: the DM share leg, and share audio plus the entire-screen
  /// voice redirect on every platform.
  @visibleForTesting
  ScreenShareService Function()? debugDmShareLegFactory;
  @visibleForTesting
  bool debugArmEveryShare = false;

  /// The excluded render child's pid while the voice redirect is armed.
  int _dmExcludePid = 0;

  /// Names the DM share-audio start running now; a start that resumes to
  /// another one, or a packet of it, is dropped.
  Object? _dmShareAudioToken;

  /// Whether the live DM share still wants the entire-screen voice redirect.
  bool _dmShareWantsRedirect() =>
      _outgoingScreenShare != null &&
      _dmShareAudio &&
      _dmSharePid == 0 &&
      _dmShareHwnd == 0 &&
      (debugArmEveryShare || Platform.isWindows);

  /// Starts [leg]'s share audio for the current source: over the data channel
  /// to the device in the call, with the entire-screen voice redirect armed
  /// once (Windows). Every await may lose the leg (an unwatch, Stop sharing,
  /// a hang-up, a switch): from then on this start opens nothing more, and
  /// a redirect it armed for nobody is disarmed.
  Future<void> _startDmShareAudio(
      ScreenShareService leg, String peerId, String callId) async {
    // Share audio rides the data channel on Windows, Linux, macOS 13+, Android
    // 10+ and iOS; mobile failures degrade gracefully to video-only.
    final dcAudio = debugArmEveryShare ||
        Platform.isWindows ||
        Platform.isLinux ||
        Platform.isAndroid ||
        Platform.isIOS ||
        (Platform.isMacOS && MacOsScreenAudioSupport.hasSckAudio);
    // Before the token: a start for a leg already gone must not take it from
    // the leg that plays now.
    if (!identical(leg, _outgoingScreenShare)) return _releaseDmRedirect();
    if (!_dmShareAudio || !dcAudio) return;
    final token = Object();
    _dmShareAudioToken = token;
    bool live() =>
        identical(_dmShareAudioToken, token) &&
        identical(leg, _outgoingScreenShare) &&
        state.callId == callId &&
        state.status == CallStatus.active &&
        state.isScreenSharing;
    Future<void> drop() async {
      if (identical(_dmShareAudioToken, token)) _dmShareAudioToken = null;
      await _releaseDmRedirect();
    }

    final webrtc = ref.read(webRtcProvider.notifier).service;
    // The data channel is device-keyed: to the device in the call, never
    // the master (Rust would pick its lowest device and relay the leg).
    final audioPeer = legPeer(peerId);
    if (!webrtc.hasPeerChannel(audioPeer)) {
      _callLog('[HOLLOW-AU-SCREEN] Ensuring WebRtcService DC for $audioPeer');
      await webrtc.connectToPeer(audioPeer);
      if (!live()) return drop();
    }

    await _armDmRedirect();
    if (!live()) return drop();

    final streamId =
        leg.pc?.getLocalStreams().firstOrNull?.id ?? 'call_$callId';
    _callLog('[HOLLOW-AU-SCREEN] Starting screen audio capture (stream=$streamId)');
    // A close of the leg during this start stops what it opens (the leg's own
    // audio generation); a packet leaves only while this start is current.
    await _dmCapturing(() => leg.startScreenAudioCapture(
          streamId,
          pid: _dmSharePid,
          windowHwnd: _dmShareHwnd,
          excludePid: _voiceRedirectActive ? _dmExcludePid : 0,
          onPacket: (packet) {
            if (!live()) return;
            webrtc.sendScreenAudio(audioPeer, packet);
          },
        ));
    await _releaseDmRedirect();
  }

  /// ENTIRE-SCREEN anti-echo (Windows): the remote call voice plays from
  /// hollow.exe, so it is rendered out-of-process and THAT pid excluded from the
  /// capture; Hollow's own in-app media is still captured.
  Future<void> _armDmRedirect() async {
    if (!_dmShareWantsRedirect() || _voiceRedirectActive) return;
    try {
      _dmExcludePid = await _service.startVoiceRedirect();
      _voiceRedirectActive = _dmExcludePid != 0;
      _callLog('[HOLLOW-AU-SCREEN] Voice redirect '
          '${_voiceRedirectActive ? "armed (pid=$_dmExcludePid)" : "not armed "
              "(voices will be excluded via hollow.exe fallback)"}');
    } catch (e) {
      _callLog('[HOLLOW-AU-SCREEN] Voice redirect failed to arm: $e');
    }
    await _redirectHeardSound();
  }

  /// Test seam: stands in for the native redirect of a share's sound.
  @visibleForTesting
  Future<void> Function(
          List<({RTCRtpReceiver receiver, double volume})> heard)?
      debugRedirectSound;

  /// The sound of the share we watch joins the voice in the redirect's child:
  /// played in Hollow itself it would leave again inside our own entire-screen
  /// share.
  Future<void> _redirectHeardSound() async {
    final leg = _incomingScreenShare;
    if (leg == null || !_voiceRedirectActive) return;
    try {
      final heard = await leg.heardSound();
      if (heard.isEmpty || !_voiceRedirectActive) return;
      await (debugRedirectSound ?? Helper.voiceRedirectStart)(heard);
    } catch (e) {
      _callLog('[HOLLOW-AU-SCREEN] The watched share\'s sound was not '
          'redirected: $e');
    }
  }

  bool _dmShareSwitching = false;

  /// Moves our live DM share to another screen or window without ending it
  /// (#172): the leg, its sender and frame cryptor stay, so the peer keeps
  /// watching with no new prompt. The share audio is captured again for the
  /// new source. A cancelled or failed capture leaves the share as it was; a
  /// leg that cannot carry the new source is offered again from it.
  Future<bool> switchScreenShareSource(
    String sourceId, {
    int pid = 0,
    int windowHwnd = 0,
  }) async {
    final peerId = state.peerId;
    final callId = state.callId;
    if (peerId == null ||
        callId == null ||
        state.status != CallStatus.active ||
        !state.isScreenSharing ||
        _dmShareStarting ||
        _dmShareSwitching) {
      return false;
    }
    final gen = _dmShareGen;
    bool lost() =>
        gen != _dmShareGen ||
        state.callId != callId ||
        state.status != CallStatus.active ||
        !state.isScreenSharing;
    _dmShareSwitching = true;
    MediaStream? capture;
    try {
      capture = await ShareCapture.open(
          sourceId: sourceId,
          width: _dmShareMaxWidth,
          height: _dmShareMaxHeight,
          fps: _dmShareFps);
      if (lost()) return false;
      final old = _dmScreenStream;
      // The source moves before the first await: a leg built from here on (a
      // re-watch) sends this capture and captures this source's audio.
      _dmScreenStream = capture;
      _dmSharePid = pid;
      _dmShareHwnd = windowHwnd;
      final next = capture;
      capture = null;
      _dmScreenPreviewRenderer?.srcObject = next;
      final leg = _outgoingScreenShare;
      if (leg != null && !identical(leg, _dmLegInBuild)) {
        if (_dmShareAudio) {
          // The old source's audio stops first, then the redirect disarms
          // when the new source is not a whole screen (the stop order).
          _dmShareAudioToken = null;
          await _dmCapturing(() async {
            await leg.stopScreenAudioCapture();
            await _shareLegSounds[leg]?.stop();
          });
          await _releaseDmRedirect();
        }
        var moved = false;
        try {
          moved = await leg.replaceCaptureStream(next);
        } catch (e) {
          _callLog('[HOLLOW-CALL] The share leg could not take the new source: $e');
        }
        if (!lost() && identical(leg, _outgoingScreenShare)) {
          if (!moved) {
            // Never left on the capture about to stop, nor above its cap.
            await _sendDmScreenOffer();
          } else if (leg.carriesSound) {
            await _armDmRedirect();
            // Stopped and given back while the redirect was armed.
            final playing = !lost() &&
                identical(leg, _outgoingScreenShare) &&
                await _dmCapturing(() async =>
                    await _shareLegSounds[leg]?.play(_dmSoundCapture) ?? false);
            if (lost() || !identical(leg, _outgoingScreenShare)) {
              await _releaseDmRedirect();
            } else if (!playing) {
              _giveUpDmSound(leg);
            }
          } else if (_dmShareAudio) {
            await _startDmShareAudio(leg, peerId, callId);
          }
        }
      }
      await ShareCapture.close(old, null);
      _callLog('[HOLLOW-CALL] Share moved to a new source');
      return true;
    } catch (e) {
      _callLog('[HOLLOW-CALL] Share source switch failed, keeping the old one: $e');
      return false;
    } finally {
      _dmShareSwitching = false;
      await ShareCapture.close(capture, null);
    }
  }

  void _showToast(String message) {
    final overlay = hollowNavigatorKey.currentState?.overlay;
    final overlayContext = overlay?.context;
    if (overlay == null || overlayContext == null || !overlayContext.mounted) {
      return;
    }
    HollowToast.show(overlayContext, message,
        type: HollowToastType.error, overlayState: overlay);
  }

  /// Dispose the provider-owned DM capture stream + preview + poller.
  Future<void> _teardownDmShareCapture() async {
    _dmShareGen++;
    _dmShareAudioToken = null;
    _dmScreenTrackPoller?.cancel();
    _dmScreenTrackPoller = null;
    if (_dmScreenPreviewRenderer != null) {
      _dmScreenPreviewRenderer!.srcObject = null;
      await _dmScreenPreviewRenderer!.dispose();
      _dmScreenPreviewRenderer = null;
    }
    // track.stop() is async, so a forEach would let the stream dispose out from
    // under its own tracks. Unawaited WebRTC teardown is the ~200 MB/session leak.
    for (final t in _dmScreenStream?.getTracks() ?? []) {
      try { await t.stop(); } catch (_) {}
    }
    await _dmScreenStream?.dispose();
    _dmScreenStream = null;
  }

  /// Poll the capture track to detect the shared window/source closing.
  void _startDmScreenTrackPoller() {
    _dmScreenTrackPoller?.cancel();
    bool stopping = false;
    _dmScreenTrackPoller =
        Timer.periodic(const Duration(seconds: 2), (_) async {
      if (stopping) return;
      if (_dmScreenStream == null) {
        _dmScreenTrackPoller?.cancel();
        return;
      }
      final tracks = _dmScreenStream!.getVideoTracks();
      if (tracks.isEmpty || tracks.first.muted == true) {
        stopping = true;
        debugPrint('[HOLLOW-CALL] Screen track ended — stopping share');
        await stopScreenShare();
      }
    });
  }

  /// Disarm the entire-screen anti-echo voice redirect: restores in-process
  /// playout and shuts the renderer child down. No-op when not armed.
  Future<void> _disarmVoiceRedirect() async {
    if (!_voiceRedirectActive) return;
    _voiceRedirectActive = false;
    try {
      await _service.stopVoiceRedirect();
      ShareAudioLevel.refreshLegs();
      _callLog('[HOLLOW-AU-SCREEN] Voice redirect disarmed');
    } catch (e) {
      _callLog('[HOLLOW-AU-SCREEN] Voice redirect disarm failed: $e');
    }
  }

  /// Stop screen sharing.
  Future<void> stopScreenShare() async {
    // Idempotent teardown — only sound off if a share was actually up.
    if (state.isScreenSharing) {
      SoundService.instance.play(HollowSound.leaveStream, duringCall: true);
    }
    ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.dmCall, false);
    _dmPeerWantsShare = false;
    _dmViewerWidth = 0;
    _dmViewerHeight = 0;
    _dmViewerTakesTrack = false;
    _dmShareStopping = true;
    try {
      // Stop the capturer FIRST, then disarm: otherwise the window where the
      // remote voice's in-process volume is restored gets captured (echo blip).
      try {
        await _closeShareLeg(_takeOutgoingScreenShare());
      } catch (e) {
        // The capture below ends whatever became of the leg.
        _callLog('[HOLLOW-CALL] Our share\'s leg did not close cleanly: $e');
      }
      await _endDmSounds();
      await _releaseDmRedirect();
      await _teardownDmShareCapture();
      state = state.copyWith(
          isScreenSharing: false,
          peerWatchingMyShare: false,
          clearScreenShareLabel: true);
    } finally {
      _dmShareStopping = false;
      // A watch that came meanwhile asked for the share that just ended.
      _dmPeerWantsShare = false;
    }

    final peerId = state.peerId;
    final callId = state.callId;
    if (peerId != null && callId != null) {
      _sendSignal(peerId, 'screen_state',
          jsonEncode({'call_id': callId, 'enabled': false}));
    }
  }

  /// Sharer side of opt-in watching (issue #38): the peer asked to start or
  /// stop receiving our share.
  Future<void> _handleScreenWatch(String peerId, String payload) async {
    final json = jsonDecode(payload) as Map<String, dynamic>;
    final callId = json['call_id'] as String? ?? '';
    final want = json['want'] as bool? ?? false;
    if (state.callId != callId) return;
    final viewerW = (json['viewer_width'] as num?)?.toInt() ?? 0;
    final viewerH = (json['viewer_height'] as num?)?.toInt() ?? 0;
    debugPrint('[HOLLOW-CALL] Screen watch from $peerId: want=$want '
        'viewer=${viewerW}x$viewerH');

    if (want) {
      _dmPeerWantsShare = true;
      _dmViewerWidth = viewerW;
      _dmViewerHeight = viewerH;
      _dmViewerTakesTrack = json['audio_track'] as bool? ?? false;
      if (!state.isScreenSharing) return;
      if (!state.peerWatchingMyShare) {
        state = state.copyWith(peerWatchingMyShare: true);
      }
      if (_outgoingScreenShare != null) {
        // A re-sent watch is a cap change: try live setParameters first, and
        // renegotiate when the sender rejects it (Windows libwebrtc always does),
        // which closes the old PC and re-offers with the cap on init sendEncodings.
        final (effW, effH) = _dmEffectiveCap();
        final ok = await _outgoingScreenShare!.updateResolutionCap(effW, effH);
        if (!ok) {
          debugPrint('[HOLLOW-CALL] Live cap change rejected — '
              're-offering share at ${effW}x$effH');
          await _sendDmScreenOffer();
        }
      } else {
        await _sendDmScreenOffer();
      }
    } else {
      _dmPeerWantsShare = false;
      if (state.peerWatchingMyShare) {
        state = state.copyWith(peerWatchingMyShare: false);
      }
      final outgoing = _takeOutgoingScreenShare();
      await _closeShareLeg(outgoing);
      await _releaseDmRedirect();
      if (outgoing != null) {
        debugPrint('[HOLLOW-CALL] Stopped sending share (viewer opted out)');
      }
    }
  }

  /// The resolution cap for the outgoing DM share PC: the share quality clamped
  /// to the peer's reported MONITOR. No per-viewer opt-out.
  (int, int) _dmEffectiveCap() => ScreenShareService.effectiveViewerCap(
        _dmShareMaxWidth,
        _dmShareMaxHeight,
        _dmViewerWidth,
        _dmViewerHeight,
      );

  /// Viewer side of opt-in watching (issue #38): request the remote share.
  Future<void> watchRemoteScreenShare() async {
    if (state.status != CallStatus.active) return;
    if (!state.remoteScreenSharing || state.watchingRemoteShare) return;
    final peerId = state.peerId!;
    final callId = state.callId!;

    state = state.copyWith(watchingRemoteShare: true);
    _earlyShareIce.clear();
    _offersPredateOurRebuild = false;
    // Ship our display resolution so the sharer clamps to what we can show.
    final (viewerW, viewerH) = largestDisplayResolution();
    _sendSignal(
        peerId,
        'screen_watch',
        jsonEncode({
          'call_id': callId,
          'want': true,
          'viewer_width': viewerW,
          'viewer_height': viewerH,
          // A hint of what this build can play; the leg we are offered is
          // judged on its own.
          'audio_track': _takesShareTrack,
        }));

    // If no offer produces a live track in time, revert so the view doesn't spin.
    _dmWatchConnectTimer?.cancel();
    _dmWatchConnectTimer = Timer(const Duration(seconds: 20), () {
      _dmWatchConnectTimer = null;
      if (!state.watchingRemoteShare) return;
      if (screenShareRenderer != null) return;
      debugPrint('[HOLLOW-CALL] Watch timed out — reverting');
      stopWatchingRemoteScreenShare();
      _showToast("Couldn't connect to the screen share");
    });
  }

  /// Viewer side of opt-in watching (issue #38): stop receiving the remote
  /// share (the badge stays — the peer is still sharing).
  Future<void> stopWatchingRemoteScreenShare() async {
    if (!state.watchingRemoteShare) return;
    _dmWatchConnectTimer?.cancel();
    _dmWatchConnectTimer = null;
    // Source quality is a per-watch-session opt-in — never sticky.
    state = state.copyWith(
        watchingRemoteShare: false);

    final incoming = _takeIncomingScreenShare();
    ref.read(callShareRouteProvider.notifier).clear();

    // Before the close: a Watch pressed during it must not be taken back.
    final peerId = state.peerId;
    final callId = state.callId;
    try {
      if (peerId != null && callId != null) {
        _sendSignal(peerId, 'screen_watch',
            jsonEncode({'call_id': callId, 'want': false}));
      }
    } finally {
      // Whatever the signal did: no field holds the leg any more.
      await _closeWatchedLeg(incoming);
    }
  }

  /// The signals a call takes before the person called accepts it. Anything
  /// else, a type this build does not know included, could build or feed media:
  /// an offer sent behind the invite opened the microphone of a phone that
  /// still rang.
  static const _beforeAccept = {
    'invite',
    'invite_busy',
    'answered_elsewhere',
    'accept',
    'reject',
    'end',
    'busy',
    // A caller that mutes while it rings; only flips two badges.
    'audio_state',
  };

  /// Accepted and not being ended: a teardown keeps the status until its end.
  bool get _accepted =>
      _ending == null &&
      (state.status == CallStatus.connecting ||
          state.status == CallStatus.active);

  /// Whether [callId] is the live call and accepted: the only call whose
  /// signals may open the microphone. Asked again after every await on the way.
  bool _mayBuildMedia(String callId) => state.callId == callId && _accepted;

  /// Whether media just built for [callId] still has its call. One that ended
  /// meanwhile found nothing to close, so its microphone is closed here, and
  /// before a newer accepted call's offer could be answered on it; media that
  /// is already the newer call's is left alone.
  Future<bool> _mediaKept(String callId) async {
    if (_mayBuildMedia(callId)) return true;
    _callLog('[HOLLOW-CALL] Call $callId ended while its media was built');
    if (!_accepted || _service.activeCallId == callId) {
      await _service.endCall();
    }
    return false;
  }

  /// Master dispatcher for incoming call signals from Rust events.
  ///
  /// Every signal but an invite belongs to the live call, so it must come from
  /// that call's peer: the call id alone let anyone who learned it end, answer
  /// or re-point someone else's call (M1). [peerId] is the sender's identity;
  /// [fromDevice] the device Rust heard it from, which an invite or accept
  /// makes the call's leg device.
  Future<void> handleCallSignal(
      String peerId, String signalType, String payload,
      {String? fromDevice}) async {
    if (signalType != 'invite' &&
        signalType != 'invite_busy' &&
        !_fromCallPeer(peerId)) {
      debugPrint('[HOLLOW-CALL] Dropped $signalType from $peerId: not the peer of the live call');
      return;
    }
    if (!_accepted && !_beforeAccept.contains(signalType)) {
      _callLog('[HOLLOW-SECURITY] Dropped $signalType from $peerId: the call '
          'is not accepted');
      return;
    }
    try {
      switch (signalType) {
        case 'invite':
          _handleInvite(peerId, payload, fromDevice);
        case 'invite_busy':
          _handleInviteBusy(peerId, payload);
        case 'answered_elsewhere':
          await _handleAnsweredElsewhere(peerId, payload);
        case 'accept':
          await _handleAccept(peerId, payload, fromDevice);
        case 'reject':
          _handleReject(peerId, payload);
        case 'end':
          await _handleEnd(peerId, payload);
        case 'busy':
          _handleBusy(peerId, payload);
        case 'media_restart':
          await _handleMediaRestart(peerId, payload);
        case 'sdp_offer':
          await _handleSdpOffer(peerId, payload);
        case 'sdp_answer':
          await _handleSdpAnswer(peerId, payload);
        case 'sdp_over_cap':
          final callId = (jsonDecode(payload) as Map)['call_id'];
          if (callId == state.callId) _onSdpOverCap();
        case 'ice':
          await _handleIce(peerId, payload);
        case 'video_state':
          _handleVideoState(peerId, payload);
        case 'audio_state':
          _handleAudioState(peerId, payload);
        case 'screen_state':
          await _handleScreenState(peerId, payload);
        case 'screen_offer':
          await _handleScreenOffer(peerId, payload);
        case 'screen_answer':
          await _handleScreenAnswer(peerId, payload);
        case 'screen_ice':
          await _handleScreenIce(peerId, payload);
        case 'screen_watch':
          await _handleScreenWatch(peerId, payload);
        case 'recording_start':
          ref.read(recordingProvider.notifier).onRemoteRecordingStart(peerId);
        case 'recording_stop':
          ref.read(recordingProvider.notifier).onRemoteRecordingStop(peerId);
      }
    } catch (e) {
      debugPrint('[HOLLOW-CALL] Signal error ($signalType from $peerId): $e');
    }
  }

  /// Handle the relay reporting this peer offline.
  ///
  /// NOT a hangup: relay presence and the media path are different sockets, and
  /// a WS reconnect makes a peer vanish for seconds while TURN carries their
  /// voice. Once the call is up this is corroboration only, shortening the
  /// hold-open window when the media link is ALSO in trouble. Before connect
  /// there is no media path to judge by, so it still fails fast.
  Future<void> handlePeerDisconnected(String peerId) async {
    ref.read(recordingProvider.notifier).onPeerDisconnected(peerId);
    if (state.peerId != peerId || state.status == CallStatus.idle) return;

    final watch = _linkWatch;
    if (watch == null) {
      debugPrint('[HOLLOW-CALL] Peer $peerId disconnected before connect, '
          'ending call');
      await _endOnce(CallEndCause.linkLost, () async {
        await _service.endCall();
        await _cleanup();
      });
      return;
    }
    watch.notePeerPresenceLost();
  }

  /// Our relay connection is back. Deliver any hangup the peer never heard.
  ///
  /// Fire-and-forget and unconditional: a duplicate `end` is ignored by
  /// `_handleEnd`'s call-id check.
  void handleRelayReconnected() {
    final pending = _undeliveredEnd;
    if (pending == null) return;
    _undeliveredEnd = null;
    _callLog('[HOLLOW-CALL] Relay back — delivering the held hangup to '
        '${pending.peerId}');
    _sendSignal(pending.peerId, 'end', pending.callId);
  }

  /// The relay says this peer is back. Withdraws the corroboration above so a
  /// reconnect does not keep a shortened window hanging over the call.
  void handlePeerReconnected(String peerId) {
    if (state.peerId != peerId) return;
    _linkWatch?.notePeerPresenceReturned();
  }

  /// Dispose (app shutdown).
  Future<void> disposeAll() async {
    RealtimeSessionFlag.release('dm-call');
    _ringTimer?.cancel();
    _statsTimer?.cancel();
    _setupFailure.cancel();
    _linkWatch?.stop();
    _linkWatch = null;
    await _voiceService?.dispose();
    state = const CallState();
  }

  /// Schedule a getStats() dump 5 seconds after call goes active.
  void _scheduleStatsDump(String peerId) {
    _statsTimer?.cancel();
    _statsTimer = Timer(const Duration(seconds: 5), () async {
      final pc = _voiceService?.peerConnection;
      if (pc == null) {
        _callLog('[HOLLOW-STATS] No voice PC — cannot get stats');
        return;
      }

      _callLog('[HOLLOW-STATS] === AUDIO STATS 5s after call active ===');

      try {
        final stats = await pc.getStats();
        for (final report in stats) {
          final type = report.type;
          final values = report.values;

          if (type == 'outbound-rtp' && values['kind'] == 'audio') {
            _callLog('[HOLLOW-STATS] OUTBOUND-AUDIO: '
                'bytesSent=${values['bytesSent']}, '
                'packetsSent=${values['packetsSent']}, '
                'codec=${values['codecId']}');
          }

          if (type == 'inbound-rtp' && values['kind'] == 'audio') {
            _callLog('[HOLLOW-STATS] INBOUND-AUDIO: '
                'bytesReceived=${values['bytesReceived']}, '
                'packetsReceived=${values['packetsReceived']}, '
                'packetsLost=${values['packetsLost']}, '
                'codec=${values['codecId']}');
          }

          if (type == 'candidate-pair' && values['state'] == 'succeeded') {
            _callLog('[HOLLOW-STATS] ICE-PAIR: '
                'localCandidateId=${values['localCandidateId']}, '
                'remoteCandidateId=${values['remoteCandidateId']}, '
                'bytesSent=${values['bytesSent']}, '
                'bytesReceived=${values['bytesReceived']}');
          }
        }
      } catch (e) {
        _callLog('[HOLLOW-STATS] getStats failed: $e');
      }

      _callLog('[HOLLOW-STATS] === END STATS ===');
    });
  }

  void _handleInvite(String peerId, String payload, String? fromDevice) {
    String callId;
    bool withVideo = false;
    String sframeKey = '';
    if (payload.startsWith('{')) {
      final json = jsonDecode(payload) as Map<String, dynamic>;
      callId = json['call_id'] as String;
      withVideo = json['video'] as bool? ?? false;
      sframeKey = json['sframe_key'] as String? ?? '';
    } else {
      callId = payload;
    }
    // The node drops a blocked person's invite already; this holds when the
    // two block lists briefly disagree.
    if (_isBlocked(peerId)) {
      _callLog('[HOLLOW-CALL] Dropped invite from a blocked peer');
      return;
    }

    // Glare has to be settled BEFORE the busy guard: `ringing` is not `idle`, so
    // with busy first two people dialling at once busy-rejected each other. See
    // [decideInviteAction], which keeps that ordering under test.
    //
    // Identity, not raw ids: our outgoing `state.peerId` is a MASTER while an
    // inbound signal carries the sender's DEVICE.
    final links = ref.read(deviceLinkProvider);
    final action = decideInviteAction(
      ringingOutgoingToSamePerson: state.status == CallStatus.ringing &&
          state.direction == CallDirection.outgoing &&
          links.sameIdentity(state.peerId ?? '', peerId),
      idle: state.status == CallStatus.idle,
      ourMaster: links.identityOf(localPeerId),
      theirMaster: links.identityOf(peerId),
      lapsingCallWithThisDevice: state.status == CallStatus.active &&
          state.callId != callId &&
          _isCallDevice(peerId, fromDevice) &&
          callLinkLapsing,
    );

    switch (action) {
      case InviteAction.replaceLost:
        _callLog('[HOLLOW-CALL] $peerId is calling again while our '
            'call=${state.callId} with it is down: its side lost it');
        // The latest invite wins; one it replaces is told busy.
        final superseded = _pendingLostInvite;
        _pendingLostInvite = (
          peerId: peerId,
          callId: callId,
          payload: payload,
          device: fromDevice,
        );
        if (superseded != null) {
          _sendSignal(superseded.peerId, 'busy', superseded.callId);
          return;
        }
        unawaited(_replaceLostCall());
        return;
      case InviteAction.glareImpolite:
        _callLog('[HOLLOW-CALL] Glare with $peerId: impolite, keeping our '
            'call=${state.callId}');
        return;
      case InviteAction.busy:
        // _callLog, not debugPrint: a rejected invite belongs in the release log.
        _callLog('[HOLLOW-CALL] Busy, rejecting invite from $peerId');
        _sendSignal(peerId, 'busy', callId);
        // Rang while we were in another call: still a missed call from them.
        final now = DateTime.now();
        saveDmCallRecord(
          ref,
          DmCallRecord(
            callId: callId,
            peer: links.identityOf(peerId),
            outgoing: false,
            video: withVideo,
            outcome: CallOutcome.missed,
            startedAt: now,
            connectedAt: null,
            endedAt: now,
          ),
        );
        return;
      case InviteAction.glarePolite:
        final abandoned = state.callId;
        _callLog('[HOLLOW-CALL] Glare with $peerId: polite, taking theirs '
            '(abandoning call=$abandoned)');
        // Our own ringback has to stop before we become the callee.
        SoundService.instance.stopRingback();
        // Retire our invite so a peer that read it while idle isn't left ringing.
        if (abandoned != null) _sendSignal(peerId, 'end', abandoned);
      case InviteAction.ring:
        break;
    }

    // The polite glare path falls through to ordinary incoming setup, THEIR
    // sframe key included: the caller always encrypts with the key it generated
    // in startCall, so keeping ours would leave the two ends on different keys.
    _legDevice = fromDevice;
    state = CallState(
      status: CallStatus.ringing,
      peerId: peerId,
      callId: callId,
      direction: CallDirection.incoming,
      isVideoCall: withVideo,
      sframeKey: sframeKey,
    );
    _ringStartedAt = DateTime.now();
    _endCause = null;
    _lastEndCause = null;
    // The ring starts the clock on this side.
    CallSetupTrace.begin(callId: callId, outgoing: false);

    _ringTimer?.cancel();
    _ringTimer = Timer(const Duration(seconds: 30), () {
      if (state.status == CallStatus.ringing &&
          state.direction == CallDirection.incoming &&
          state.callId == callId) {
        debugPrint('[HOLLOW-CALL] Incoming ring timeout, auto-rejecting');
        unawaited(_decline(CallEndCause.ringTimeout));
      }
    });
  }

  /// The invite waiting for a lost call's teardown; an `end` naming it drops it.
  ({String peerId, String callId, String payload, String? device})?
      _pendingLostInvite;

  /// The device in the live call: the only one that may replace it.
  String? get _callDevice => state.direction == CallDirection.incoming
      ? state.peerId
      : state.answeredBy;

  /// Whether a signal from [peerId] (raw [fromDevice]) came from the device in
  /// the live call. Both call ids are the collapsed MASTER once the device is
  /// placed, so the raw devices decide; without them the call ids are devices.
  bool _isCallDevice(String peerId, String? fromDevice) =>
      (_legDevice ?? _callDevice) == (fromDevice ?? peerId);

  /// The device that rang us or answered our call: the far end of every leg of
  /// it. [CallState.peerId] is the identity, a MASTER once the device is placed.
  String? _legDevice;

  /// Who a leg of this call is with, for the leg verdict (HOL-SEC-237). The
  /// call addresses the friend's MASTER, which Rust never trusts (G1), so the
  /// call's own peer is judged as the device in the call; with none yet it
  /// stays the master and the leg fails closed (relay-only).
  @visibleForTesting
  String legPeer(String peerId) =>
      peerId == state.peerId ? (_legDevice ?? peerId) : peerId;

  /// The ICE config for a leg of this call with [peerId]: every DM call leg
  /// (voice, both share legs) builds from this, never `forPeer` directly.
  @visibleForTesting
  Map<String, dynamic> legIceConfig(String peerId) =>
      ref.read(iceConfigProvider.notifier).forPeer(legPeer(peerId));

  /// Whether a leg of this call with [peerId] is relay-only on our side.
  @visibleForTesting
  bool legRelayOnly(String peerId) =>
      ref.read(iceConfigProvider.notifier).relayOnlyWith(legPeer(peerId));

  /// Whether the live call's media link is lapsing. Overridden in tests,
  /// which have no live connection to watch.
  @visibleForOverriding
  bool get callLinkLapsing => _linkWatch?.isLapsing ?? false;

  /// Ends a call its device has lost, then takes the newest invite it sent.
  Future<void> _replaceLostCall() async {
    final lost = state.callId;
    try {
      await _hangUp(CallEndCause.linkLost);
    } catch (e) {
      _callLog('[HOLLOW-CALL] Ending the lost call failed: $e');
    }
    final next = _pendingLostInvite;
    _pendingLostInvite = null;
    if (next == null) return;
    if (state.callId == lost && state.status != CallStatus.idle) {
      _sendSignal(next.peerId, 'busy', next.callId);
      return;
    }
    // Anything that arrived meanwhile is judged as usual: ring, or busy.
    _handleInvite(next.peerId, next.payload, next.device);
  }

  Future<void> _handleAccept(
      String peerId, String payload, String? fromDevice) async {
    String callId;
    try {
      final v = jsonDecode(payload);
      callId = v['call_id'] as String? ?? payload;
    } catch (_) {
      callId = payload;
    }

    if (state.status != CallStatus.ringing ||
        state.direction != CallDirection.outgoing ||
        state.callId != callId) {
      return;
    }

    _ringTimer?.cancel();
    // They picked up; machine time starts here, everything earlier was deciding.
    CallSetupTrace.markCurrent(CallSetupTrace.kAccept);
    SoundService.instance.stopRingback();
    _legDevice = fromDevice;
    state = state.copyWith(status: CallStatus.connecting, answeredBy: peerId);

    await _ensureDevicePreferences();
    if (!_mayBuildMedia(callId)) return;

    // We are the caller: create the voice PC and offer. The camera of a video
    // call comes on once it is connected.
    final sdp = await _service.createOffer(peerId, callId);
    if (!await _mediaKept(callId)) return;

    final keyHex = state.sframeKey;
    if (keyHex.isNotEmpty) {
      final keyBytes = _hexToBytes(keyHex);
      await _service.setSframeKey(peerId, keyBytes);
      // SECURITY (Phase 6.25): Clear key bytes from memory.
      keyBytes.fillRange(0, keyBytes.length, 0);
    }

    final sdpPayload = jsonEncode({'call_id': callId, 'sdp': sdp});
    _sendSignal(peerId, 'sdp_offer', sdpPayload);
    CallSetupTrace.markCurrent(CallSetupTrace.kSdpSent);
  }

  /// The node answered busy for us (another of our devices is in a DM call):
  /// it still rang, so it is a missed call from them.
  void _handleInviteBusy(String peerId, String payload) {
    final json = jsonDecode(payload) as Map<String, dynamic>;
    final now = DateTime.now();
    _callLog('[HOLLOW-CALL] Busy on another device, missed a call from $peerId');
    saveDmCallRecord(
      ref,
      DmCallRecord(
        callId: json['call_id'] as String? ?? '',
        peer: ref.read(deviceLinkProvider).identityOf(peerId),
        outgoing: false,
        video: json['video'] as bool? ?? false,
        outcome: CallOutcome.missed,
        startedAt: now,
        connectedAt: null,
        endedAt: now,
      ),
    );
  }

  /// Another device of ours took this call first, so this one stops ringing,
  /// or (a late accept) never connects.
  Future<void> _handleAnsweredElsewhere(String peerId, String callId) async {
    if (state.callId != callId || state.direction != CallDirection.incoming) {
      return;
    }
    _callLog('[HOLLOW-CALL] Call $callId was answered on another device');
    await _endOnce(CallEndCause.answeredElsewhere, _endWithMedia);
  }

  Future<void> _handleReject(String peerId, String callId) async {
    if (state.callId != callId) return;
    debugPrint('[HOLLOW-CALL] Call rejected by $peerId');
    await _endOnce(CallEndCause.remoteReject, _endWithMedia);
  }

  /// A decline or busy ends a call at whatever stage it is, and one already
  /// picked up has a microphone open: the screen must never go first and leave
  /// it to the peer.
  Future<void> _endWithMedia() async {
    await _service.endCall();
    await _cleanup();
  }

  Future<void> _handleEnd(String peerId, String callId) async {
    final pending = _pendingLostInvite;
    if (pending != null && pending.callId == callId) {
      _pendingLostInvite = null;
      return;
    }
    if (state.callId != callId) return;
    debugPrint('[HOLLOW-CALL] Call ended by $peerId');
    await _endOnce(CallEndCause.remoteEnd, () async {
      await _closeShareLeg(_takeOutgoingScreenShare());
      await _closeWatchedLeg(_takeIncomingScreenShare());
      await _service.endCall();
      await _cleanup();
    });
  }

  Future<void> _handleBusy(String peerId, String callId) async {
    if (state.callId != callId) return;
    debugPrint('[HOLLOW-CALL] Peer $peerId is busy');
    // Tear the call down FIRST: a thrown toast used to abort _handleBusy before
    // cleanup, leaving the "Calling..." sheet stuck on screen.
    final busyPeer = peerId;
    if (await _endOnce(CallEndCause.remoteBusy, _endWithMedia)) {
      _showBusyToast(busyPeer);
    }
  }

  /// Toast the caller that the peer they dialed is already in another call.
  /// Best-effort: the notifier has no BuildContext, so it reaches for the global
  /// navigator's Overlay, guarded so a lookup failure can't crash the teardown.
  void _showBusyToast(String peerId) {
    final profile = ref.read(profileProvider)[peerId];
    final name = displayNameForPeer(profile, peerId);
    final msg = '$name is in a call, try again later';
    WidgetsBinding.instance.addPostFrameCallback((_) {
      try {
        final overlay = hollowNavigatorKey.currentState?.overlay;
        if (overlay == null) {
          debugPrint('[HOLLOW-CALL] busy toast: no overlay');
          return;
        }
        // Insert directly into the root navigator's Overlay: passing overlayState
        // avoids the Overlay.of() lookup that fails from a navigator-key context.
        HollowToast.show(
          overlay.context,
          msg,
          type: HollowToastType.info,
          overlayState: overlay,
        );
      } catch (e) {
        debugPrint('[HOLLOW-CALL] busy toast failed: $e');
      }
    });
  }

  Future<void> _handleSdpOffer(String peerId, String payload) async {
    final json = jsonDecode(payload) as Map<String, dynamic>;
    final callId = json['call_id'] as String;
    final sdp = json['sdp'] as String;

    if (!_mayBuildMedia(callId)) return;

    // A rebuild we were asked for may still be tearing down; wait for it.
    final restarting = _pendingMediaRestart;
    if (restarting != null) {
      await restarting;
      _pendingMediaRestart = null;
    }

    // Route by call identity, NOT by status: `active` is only set in onConnected,
    // which lags the SDP answer by seconds, and a renegotiation offer arriving in
    // that window fell into the initial-setup branch and was silently consumed.
    // If we already have a PC for this call, ANY further offer is a renegotiation.
    if (_service.hasActiveCall) {
      // SECURITY (Phase 6.25): prevent concurrent renegotiations, but QUEUE the
      // offer: a dropped offer is never retried, so its new track is never announced.
      if (_renegotiationInProgress) {
        _callLog('[HOLLOW-CALL] Renegotiation in progress — queueing offer');
        _queueRenegOffer(peerId, payload);
        return;
      }
      _renegotiationInProgress = true;
      var answered = false;
      var overCap = false;
      try {
        final answerSdp = await _service.handleRenegotiationOffer(sdp);
        if (answerSdp != null) {
          _notePeerVoiceSdp(sdp, answer: false);
          final answerPayload =
              jsonEncode({'call_id': callId, 'sdp': answerSdp});
          _sendSignal(peerId, 'sdp_answer', answerPayload);
          answered = true;
        }
      } on SdpSectionCapExceeded {
        overCap = true;
      } catch (e) {
        _callLog('[HOLLOW-CALL] Renegotiation answer failed: $e');
      } finally {
        _renegotiationInProgress = false;
      }
      if (overCap) {
        _onSdpOverCap();
      } else if (answered) {
        _renegOfferAttempts = 0;
        _drainQueuedRenegOffer();
        _drainRenegDue();
      } else if (_renegOfferAttempts < 2) {
        // Likely SDP glare (have-local-offer); retry after our round-trip settles.
        _renegOfferAttempts++;
        _callLog('[HOLLOW-CALL] Scheduling renegotiation offer retry '
            '(attempt $_renegOfferAttempts)');
        Future.delayed(const Duration(milliseconds: 1200), () {
          // hasActiveCall, not status==active: the call may still be connecting.
          if (_service.hasActiveCall && state.peerId == peerId) {
            _handleSdpOffer(peerId, payload);
          }
        });
      }
    } else {
      CallSetupTrace.markCurrent(CallSetupTrace.kRemoteSdp);
      await _ensureDevicePreferences();
      if (!_mayBuildMedia(callId)) return;
      // Initial call setup: always audio-only, matching createOffer above; the
      // camera is enabled post-connect via the mid-call addTrack path.
      final String answerSdp;
      try {
        answerSdp = await _service.handleOffer(peerId, callId, sdp);
      } on SdpSectionCapExceeded {
        _onSdpOverCap();
        return;
      }
      if (!await _mediaKept(callId)) return;
      _notePeerVoiceSdp(sdp, answer: false);

      final keyHex = state.sframeKey;
      if (keyHex.isNotEmpty) {
        final keyBytes = _hexToBytes(keyHex);
        await _service.setSframeKey(peerId, keyBytes);
        // SECURITY (Phase 6.25): Clear key bytes from memory.
        keyBytes.fillRange(0, keyBytes.length, 0);
      }

      final answerPayload = jsonEncode({'call_id': callId, 'sdp': answerSdp});
      _sendSignal(peerId, 'sdp_answer', answerPayload);
      CallSetupTrace.markCurrent(CallSetupTrace.kSdpSent);
      // Their rebuild reached us, so the path carries signalling.
      _linkWatch?.noteRebuildAnswered();
    }
  }

  Future<void> _handleSdpAnswer(String peerId, String payload) async {
    final json = jsonDecode(payload) as Map<String, dynamic>;
    final callId = json['call_id'] as String;
    final sdp = json['sdp'] as String;

    if (state.callId != callId) return;

    // The deadline gathering had to beat: checks can start from here.
    CallSetupTrace.markCurrent(CallSetupTrace.kRemoteSdp);
    try {
      await _service.handleAnswer(sdp);
    } on SdpSectionCapExceeded {
      _onSdpOverCap();
      return;
    }
    _linkWatch?.noteRebuildAnswered();
    _notePeerVoiceSdp(sdp, answer: true);
    // Our renegotiation round-trip settled: process any offer that collided.
    _drainQueuedRenegOffer();
    _drainRenegDue();
  }

  /// Notes the session a voice description from the peer names; the first
  /// answer from a session other than the pre-rebuild one answers our
  /// rebuild offer, and ends what predates it.
  void _notePeerVoiceSdp(String sdp, {required bool answer}) {
    final session = shareSdpSessionId(sdp);
    if (answer &&
        _rebuildAnswerAwaited &&
        (session == null || session != _peerSessionBeforeRebuild)) {
      _rebuildAnswerAwaited = false;
      _answersPredateOurRebuild = false;
      _offersPredateOurRebuild = false;
    }
    _peerVoiceSession = session;
  }

  void _queueRenegOffer(String peerId, String payload) {
    _queuedRenegOfferPeer = peerId;
    _queuedRenegOfferPayload = payload;
    // Safety net: drain even if no answer ever arrives for our own offer.
    Future.delayed(const Duration(milliseconds: 2000), _drainQueuedRenegOffer);
  }

  void _drainQueuedRenegOffer() {
    final peer = _queuedRenegOfferPeer;
    final payload = _queuedRenegOfferPayload;
    if (peer == null || payload == null) return;
    if (_renegotiationInProgress) return; // drained at next settle point
    _queuedRenegOfferPeer = null;
    _queuedRenegOfferPayload = null;
    if (_service.hasActiveCall && state.peerId == peer) {
      _callLog('[HOLLOW-CALL] Processing queued renegotiation offer');
      unawaited(_handleSdpOffer(peer, payload));
    }
  }

  Future<void> _handleIce(String peerId, String payload) async {
    final json = jsonDecode(payload) as Map<String, dynamic>;
    final callId = json['call_id'] as String;

    if (state.callId != callId) return;

    await _service.handleIceCandidate(
      callId,
      json['candidate'] as String,
      json['sdpMid'] as String?,
      (json['sdpMLineIndex'] as num?)?.toInt(),
    );
  }

  void _handleVideoState(String peerId, String payload) {
    final json = jsonDecode(payload) as Map<String, dynamic>;
    final callId = json['call_id'] as String;
    final enabled = json['enabled'] as bool;

    if (state.callId != callId) {
      _callLog('[HOLLOW-CALL] video_state DROPPED: callId mismatch '
          '(ours=${state.callId} theirs=$callId)');
      return;
    }

    _callLog('[HOLLOW-CALL] Remote video state applied: enabled=$enabled '
        '(status=${state.status})');
    state = state.copyWith(remoteVideoEnabled: enabled);

    if (enabled) {
      // Re-poke the UI after the SDP round-trip. The remote renderer lives OUTSIDE
      // provider state, so a missed ready-callback leaves the camera invisible
      // until the peer re-toggles; three cheap bumps make the first enable reliable.
      for (final d in const [
        Duration(milliseconds: 400),
        Duration(milliseconds: 1200),
        Duration(milliseconds: 2500),
      ]) {
        Future.delayed(d, () {
          if (state.remoteVideoEnabled && state.status != CallStatus.idle) {
            state = state.copyWith(
                remoteVideoTrackSeq: state.remoteVideoTrackSeq + 1);
          }
        });
      }
    }
  }

  void _handleAudioState(String peerId, String payload) {
    final json = jsonDecode(payload) as Map<String, dynamic>;
    if (json['call_id'] != state.callId) return;

    state = state.copyWith(
      remoteMuted: json['muted'] as bool? ?? false,
      remoteDeafened: json['deafened'] as bool? ?? false,
    );
  }

  Future<void> _handleScreenState(String peerId, String payload) async {
    final json = jsonDecode(payload) as Map<String, dynamic>;
    final callId = json['call_id'] as String;
    final enabled = json['enabled'] as bool;
    final quality = json['quality'] as String?;

    if (state.callId != callId) return;

    debugPrint(
        '[HOLLOW-CALL] Remote screen share: enabled=$enabled quality=$quality from $peerId');

    // Edge only: a re-announce of a live share stays silent, and so does deafen.
    if (enabled != state.remoteScreenSharing && !state.isDeafened) {
      SoundService.instance.play(
        enabled ? HollowSound.joinStream : HollowSound.leaveStream,
        duringCall: true,
      );
    }

    if (enabled && !state.remoteScreenSharing) {
      _shareRewatches = 0;
      _shareTrackOff = false;
    }
    if (!enabled) {
      // Capture + null synchronously so a concurrent screen_offer can't
      // double-tear-down the same PC, then AWAIT the close: an unawaited close
      // racing a new offer's close() corrupts the PC's threads.
      final incoming = _takeIncomingScreenShare();
      ref.read(callShareRouteProvider.notifier).clear();
      await _closeWatchedLeg(incoming);
      _dmWatchConnectTimer?.cancel();
      _dmWatchConnectTimer = null;
    }

    state = state.copyWith(
      remoteScreenSharing: enabled,
      // The watch opt-in dies with the share; a re-share asks again.
      watchingRemoteShare: enabled && state.watchingRemoteShare,
      remoteScreenShareLabel: enabled ? quality : null,
      clearRemoteScreenShareLabel: !enabled,
    );
  }

  Future<void> _handleScreenOffer(String peerId, String payload) async {
    final json = jsonDecode(payload) as Map<String, dynamic>;
    final callId = json['call_id'] as String;
    final sdp = json['sdp'] as String;

    if (state.callId != callId) return;

    // Before the watch check: a 0.15.0 sharer sealed this leg whether or not
    // we still watch, and keeps that cryptor.
    final seals = shareSdpSeals(sdp);
    _peerMarksShares = seals != null;
    final heldBefore = Set<String>.of(_oldSharerHolds);
    if (seals == null &&
        state.sframeKey.isNotEmpty &&
        !_offersPredateOurRebuild) {
      _oldSharerHolds.addAll(shareSdpKinds(sdp));
    }

    // Opt-in watching (issue #38): an offer we never asked for is dropped.
    if (!state.watchingRemoteShare) {
      debugPrint('[HOLLOW-CALL] Ignoring unsolicited screen offer from $peerId (not watching)');
      return;
    }

    debugPrint('[HOLLOW-CALL] Screen offer from $peerId');

    final iceConfig = legIceConfig(peerId);

    await _closeWatchedLeg(_takeIncomingScreenShare());

    ref.read(callShareRouteProvider.notifier).clear();
    final incoming = debugDmShareLegFactory?.call() ??
        ScreenShareService(
          localPeerId: localPeerId,
          iceServers: iceConfig,
        );
    _incomingScreenShare = incoming;
    // An unwatch, a share end, a hang-up or a newer offer took the leg.
    bool lost() => !identical(incoming, _incomingScreenShare);
    incoming.onRoute = (pair) {
      if (_incomingScreenShare != incoming) return;
      ref.read(callShareRouteProvider.notifier).set(pair?.mediaRoute);
    };

    incoming.onIceCandidate = (candidate) {
      _sendSignal(peerId, 'screen_ice', jsonEncode({
        'call_id': callId,
        'candidate': candidate.candidate,
        'sdpMid': candidate.sdpMid,
        'sdpMLineIndex': candidate.sdpMLineIndex,
        'role': 'answerer',
      }));
    };

    incoming.onRemoteTrackReady = () {
      _dmWatchConnectTimer?.cancel();
      _dmWatchConnectTimer = null;
      debugPrint('[HOLLOW-CALL] Screen share remote track ready');
      state = state.copyWith();
    };

    // Fresh legs at both ends, from the same three re-watches a failing
    // decryptor gets.
    void rewatch(String what) {
      if (lost() || !state.watchingRemoteShare) return;
      if (_shareRewatches >= 3) {
        _callLog('[HOLLOW-CALL] The share we watch $what; '
            'not watching it again');
        return;
      }
      _shareRewatches++;
      _callLog('[HOLLOW-CALL] The share we watch $what; watching it again');
      unawaited(_rewatchRemoteShare().catchError((Object _) {}));
    }

    // Connected, fed and black (#202).
    incoming.onBlind = (why) => rewatch('shows nothing ($why)');
    incoming.onDisconnected = () {
      // A leg only suspected dead often comes back by itself, and until then
      // it shows the last picture.
      if (!incoming.failed || lost()) return;
      if (_shareRewatches < 3) return rewatch('lost its connection');
      _callLog('[HOLLOW-CALL] The share we watch lost its connection for the '
          'last time; no longer watching it');
      unawaited(stopWatchingRemoteScreenShare().catchError((Object _) {}));
      _showToast("Couldn't connect to the screen share");
    };
    incoming.onSoundUnopened = () {
      if (!lost()) _dropShareTrack('has a sound nothing opens');
    };
    incoming.onSound = (_) => unawaited(_redirectHeardSound());

    try {
      final output = await ref.read(audioOutputDeviceProvider.future);
      incoming.preferredAudioOutputDeviceId = output;
    } catch (_) {}

    // The leg queues them until the offer below is applied.
    final early = List.of(_earlyShareIce);
    _earlyShareIce.clear();
    for (final c in early) {
      await incoming.handleIceCandidate(
          c.candidate!, c.sdpMid, c.sdpMLineIndex);
    }

    // Its sound is taken on this leg only when the sharer sealed it and we hold
    // the call's key; any other way it comes over the data channel.
    final opener = _takesShareTrack &&
            (seals?.contains(kShareSoundKind) ?? false)
        ? await _shareCryptor()
        : null;
    if (lost()) {
      await _closeWatchedLeg(incoming);
      return;
    }
    final answerSdp = await incoming.handleOffer(sdp,
        sound: opener == null
            ? null
            : ShareSoundHearing(
                name: _shareLegName(incoming, peerId),
                cryptors: () => opener,
                watched: () => !lost() && state.watchingRemoteShare));
    if (lost()) {
      await _closeWatchedLeg(incoming);
      return;
    }

    // A marking sharer names what it sealed; a 0.15.0 one sealed each kind it
    // held no cryptor for yet.
    final opened = await _openShareLeg(incoming, peerId, seals,
        oldSharerHeld: heldBefore);
    if (lost()) {
      await _closeWatchedLeg(incoming);
      return;
    }
    if (!opened) {
      // Its frames would arrive sealed with nothing to open them: no answer,
      // so the watch times out instead of freezing.
      _callLog('[HOLLOW-CALL] Share leg from $peerId not answered: its '
          'decryptor could not be made');
      await _closeWatchedLeg(_takeIncomingScreenShare());
      return;
    }

    // The answer names the leg it answers.
    _sendSignal(
        peerId,
        'screen_answer',
        jsonEncode(
            {'call_id': callId, 'sdp': markShareAnswer(answerSdp, sdp)}));
  }

  Future<void> _handleScreenAnswer(String peerId, String payload) async {
    final json = jsonDecode(payload) as Map<String, dynamic>;
    final callId = json['call_id'] as String;
    final sdp = json['sdp'] as String;

    if (state.callId != callId) return;

    // Even for a leg already gone: a 0.15.0 viewer opened it before answering
    // and keeps that decryptor.
    final marked = sdpMarksShareSframe(sdp);
    _peerMarksShares = marked;
    if (!marked && state.sframeKey.isNotEmpty && !_answersPredateOurRebuild) {
      _oldViewerHolds.addAll(shareSdpKinds(sdp));
    }

    final leg = _outgoingScreenShare;
    if (leg == null) return;
    // A 0.15.0 answer names no leg and lands on the live one, as it did.
    final named = shareSdpAnsweredLeg(sdp);
    if (named != null && named != _shareLegOffers[leg]) {
      _callLog('[HOLLOW-CALL] Screen answer from $peerId for an earlier leg '
          'dropped');
      return;
    }

    debugPrint('[HOLLOW-CALL] Screen answer from $peerId');
    await leg.handleAnswer(sdp);
  }

  Future<void> _handleScreenIce(String peerId, String payload) async {
    final json = jsonDecode(payload) as Map<String, dynamic>;
    final callId = json['call_id'] as String;

    if (state.callId != callId) return;

    final candidate = json['candidate'] as String;
    final sdpMid = json['sdpMid'] as String?;
    final sdpMLineIndex = (json['sdpMLineIndex'] as num?)?.toInt();
    final role = json['role'] as String;

    // Offerer's candidates go to our incoming PC, answerer's to our outgoing.
    if (role == 'offerer') {
      final leg = _incomingScreenShare;
      if (leg != null) {
        await leg.handleIceCandidate(candidate, sdpMid, sdpMLineIndex);
      } else if (_earlyShareIce.length < _maxEarlyShareIce) {
        _earlyShareIce.add(RTCIceCandidate(candidate, sdpMid, sdpMLineIndex));
      }
    } else {
      await _outgoingScreenShare?.handleIceCandidate(
          candidate, sdpMid, sdpMLineIndex);
    }
  }

  String get localPeerId => ref.read(identityProvider).peerId ?? '';

  void _sendSignal(String peerId, String signalType, String payload) {
    network_api.callSendSignal(
      peerId: peerId,
      signalType: signalType,
      payload: payload,
    );
  }

  /// Writes the ending call's line into its DM, once per call.
  void _recordEndedCall() {
    final peerId = state.peerId;
    final callId = state.callId;
    final ringStartedAt = _ringStartedAt;
    final direction = state.direction;
    if (peerId == null || callId == null || ringStartedAt == null ||
        direction == null || _endCause == CallEndCause.answeredElsewhere) {
      return;
    }
    final outgoing = direction == CallDirection.outgoing;
    saveDmCallRecord(
      ref,
      DmCallRecord(
        callId: callId,
        peer: ref.read(deviceLinkProvider).identityOf(peerId),
        outgoing: outgoing,
        video: state.isVideoCall,
        outcome: classifyCallEnd(
          outgoing: outgoing,
          pickedUp: state.status != CallStatus.ringing,
          connected: state.startedAt != null,
          cause: _endCause ?? CallEndCause.linkLost,
        ),
        startedAt: ringStartedAt,
        connectedAt: state.startedAt,
        endedAt: DateTime.now(),
      ),
    );
  }

  /// Runs [teardown] as the call's one end, for [cause]. An end arriving while
  /// another runs (their `end` crossing our hang-up, a busy, the link giving
  /// out) waits for it and changes nothing: the first end keeps its cause, so
  /// the call's line and the lost-call linger read as that end. False then.
  Future<bool> _endOnce(
      CallEndCause cause, Future<void> Function() teardown) async {
    final inFlight = _ending;
    if (inFlight != null) {
      _callLog('[HOLLOW-CALL] ${cause.name} during an end: leaving it to '
          'that end');
      await inFlight;
      return false;
    }
    final done = Completer<void>();
    _ending = done.future;
    _endCause = cause;
    try {
      await teardown();
    } finally {
      _ending = null;
      done.complete();
    }
    return true;
  }

  Future<void> _cleanup() async {
    // Before the first await: a share leg resuming during this end must not
    // key a new share cryptor service with the ending call's key.
    _shareCryptorsEnded = state.callId;
    _legDevice = null;
    _legTrustPending = false;
    _endingUntrusted = false;
    _trustRebuildTimer?.cancel();
    _trustRebuildTimer = null;
    _recordEndedCall();
    _lastEndCause ??= _endCause ?? CallEndCause.linkLost;
    _ringStartedAt = null;
    _endCause = null;
    // A call that never reached `connected` still has a story worth reading.
    CallSetupTrace.finishCurrent(reason: 'torn-down');
    _ringTimer?.cancel();
    _ringTimer = null;
    // The single teardown chokepoint — reject, busy, ring timeout, remote end
    // and local hang-up all land here, so the ringback can't outlive the call.
    SoundService.instance.stopRingback();
    // Hang-up cue, only for a call that actually connected: a decline or ring
    // timeout already announces itself, and a "left" tone there would read as
    // "they hung up on you". Borrows the leave-voice asset (#55).
    if (state.status == CallStatus.active) {
      SoundService.instance.play(HollowSound.leaveVoice, duringCall: true);
    }
    _statsTimer?.cancel();
    _statsTimer = null;
    _setupFailure.cancel();
    _linkWatch?.stop();
    _linkWatch = null;
    _mediaRestartAt = null;
    _mediaRestartInFlight = false;
    _pendingMediaRestart = null;
    _forcedRebuildRetry?.cancel();
    _forcedRebuildRetry = null;
    _forcedRebuilds.clear();
    _restoreVideoAfterRestart = false;
    _cameraPressed = null;
    _mediaRebuilding = false;
    RealtimeSessionFlag.release('dm-call');
    CallAudioHold.release('dm-call');
    ref.read(callLinkHealthProvider.notifier).clear();
    ref.read(callMediaRouteProvider.notifier).clear();
    ref.read(callShareRouteProvider.notifier).clear();
    ref.read(callNetworkDelayProvider.notifier).clear();
    // Whoever recorded this call has stopped, or says so once we no longer
    // listen: the mark must not reach the next call.
    ref.read(recordingProvider.notifier).dropRemoteRecorders(_fromCallPeer);
    // _undeliveredEnd is deliberately NOT cleared here: _cleanup runs as part of
    // the teardown that queued it. It is cleared on delivery.
    _iceRepairTimer?.cancel();
    _iceRepairTimer = null;
    _iceRepairDone = false;
    _renegotiationInProgress = false;
    _dropRenegDue();
    _queuedRenegOfferPeer = null;
    _queuedRenegOfferPayload = null;
    _renegOfferAttempts = 0;
    _lastRemoteVolume = 1.0;
    if (_screenAudioRenderer != null) {
      ShareAudioLevel.detach(_screenAudioRenderer!);
      await _screenAudioRenderer!.stop();
      _screenAudioRenderer = null;
    }
    ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.dmCall, false);
    final rx = _shareAudioRx;
    _shareAudioRx = null;
    try {
      ref
          .read(webRtcProvider.notifier)
          .service
          .releaseScreenAudioReceived(rx);
    } catch (_) {}
    // Phase 6.25: Dispose screen share services to prevent GPU/memory leaks.
    await _closeShareLeg(_takeOutgoingScreenShare());
    await _endDmSounds();
    await _closeWatchedLeg(_takeIncomingScreenShare());
    // Opt-in watching (issue #38): call over = capture + watch state over.
    _dmPeerWantsShare = false;
    _dmViewerWidth = 0;
    _dmViewerHeight = 0;
    _dmViewerTakesTrack = false;
    _dmWatchConnectTimer?.cancel();
    _dmWatchConnectTimer = null;
    // The call's share cryptors end with it, after every share leg closed.
    final shareCryptors = _shareCryptors;
    _shareCryptors = null;
    _peerMarksShares = null;
    _oldViewerHolds.clear();
    _oldSharerHolds.clear();
    _shareLegsStale = false;
    _answersPredateOurRebuild = false;
    _offersPredateOurRebuild = false;
    _rebuildAnswerAwaited = false;
    _peerSessionBeforeRebuild = null;
    _peerVoiceSession = null;
    _cancelDecryptTimers();
    _shareTxState = null;
    _shareRxState = null;
    _shareRewatches = 0;
    _shareTrackOff = false;
    try {
      await (await shareCryptors)?.dispose();
    } catch (_) {}
    await _teardownDmShareCapture();
    // Disarm the anti-echo redirect AFTER the capturer is gone, so the restored
    // voice isn't briefly re-captured.
    await _disarmVoiceRedirect();
    ref.read(focusedDmSourceProvider.notifier).state =
        const DmFocusedSource.none();
    // So the next call doesn't inherit a stale speakerphone state; a voice room
    // still live owns the route, and a call that never reached media never set it.
    if (_isMobile &&
        _ownsRoute &&
        !ref.read(voiceChannelProvider).inVoiceSession) {
      unawaited(Helper.setSpeakerphoneOn(false).catchError((_) {}));
      ref.read(audioRouteProvider.notifier).reset();
    }
    _ownsRoute = false;
    ref.read(callLevelProvider.notifier).reset();
    state = const CallState();
    // The call's media is gone: listening for the overlay may resume.
    overlayMic.release(OverlayMicHold.dmCall);
  }

  /// Whether share audio arriving from [peerId] may play (HOL-SEC-058): only the
  /// call's peer, and only for a share we asked to watch, or any open data channel
  /// could play into this output; and not beside the same sound on its leg.
  bool acceptsShareAudioFrom(String peerId) =>
      _fromCallPeer(peerId) &&
      state.watchingRemoteShare &&
      !(_incomingScreenShare?.hearsSound ?? false);

  /// Whether [peerId] (device or master) is the same person as the live call's
  /// peer. The stored peer is a master for an outgoing call and may be a device
  /// for an incoming one, so both sides collapse to the identity.
  bool _fromCallPeer(String peerId) {
    final callPeer = state.peerId;
    if (callPeer == null) return false;
    final links = ref.read(deviceLinkProvider);
    return links.identityOf(callPeer) == links.identityOf(peerId);
  }

  String _generateCallId() {
    final r = Random.secure();
    return List.generate(
            16, (_) => r.nextInt(256).toRadixString(16).padLeft(2, '0'))
        .join();
  }

  /// Generate a random 32-byte SFrame key (hex-encoded).
  String _generateSframeKey() {
    final r = Random.secure();
    return List.generate(
            32, (_) => r.nextInt(256).toRadixString(16).padLeft(2, '0'))
        .join();
  }

  /// The call's share cryptors, keyed with the call key on first use; null
  /// without a key or when they cannot start (the next leg tries again).
  Future<FrameCryptorService?> _shareCryptor() {
    final keyHex = state.sframeKey;
    final callId = state.callId;
    if (keyHex.isEmpty || callId == null || callId == _shareCryptorsEnded) {
      return Future.value(null);
    }
    if (_shareCryptorsCall != callId) {
      // Another call's service, keyed with its key: never sealed under here.
      final stale = _shareCryptors;
      _shareCryptors = null;
      if (stale != null) {
        unawaited(
            stale.then((fc) => fc?.dispose()).catchError((Object _) {}));
      }
      _shareCryptorsCall = callId;
    }
    final held = _shareCryptors;
    if (held != null) return held;
    final started = _startShareCryptors(keyHex);
    _shareCryptors = started;
    // A service that could not start is tried again by the next leg.
    unawaited(started.then((fc) {
      if (fc == null && identical(_shareCryptors, started)) {
        _shareCryptors = null;
      }
    }));
    return started;
  }

  Future<FrameCryptorService?> _startShareCryptors(String keyHex) async {
    final fc = FrameCryptorService(
        factory: debugShareCryptorFactory ?? _service.frameCryptor?.factory);
    try {
      await fc.init(sharedKey: true);
      final key = _hexToBytes(keyHex);
      // rotateKey, never setSharedKey: it also points every cryptor at the slot.
      await fc.rotateKey(0, key);
      key.fillRange(0, key.length, 0);
      fc.onCryptorStateChanged = _onShareCryptorState;
      return fc;
    } catch (e) {
      _callLog('[HOLLOW-CALL] Share cryptors could not start: $e');
      try {
        await fc.dispose();
      } catch (_) {}
      return null;
    }
  }

  static String _shareKind(MediaStreamTrack? track) =>
      'screen_${track?.kind ?? 'video'}';

  String _shareLegName(ScreenShareService leg, String peerId) =>
      _shareLegNames[leg] ??= 'screen:$peerId/${++_shareLegSeq}';

  /// The cryptor name part for the [n]th sender or receiver of [kind] in one
  /// leg: every one of them gets its own cryptor, and a kind's first keeps the
  /// plain name.
  static String _cryptorKind(String kind, int n) => n == 0 ? kind : '$kind#$n';

  /// Seals [leg]'s senders as its viewer will open them and returns the kinds
  /// sealed. A viewer that marks its shares, or one not heard from yet, gets
  /// every kind sealed; a 0.15.0 viewer only the kinds it holds no decryptor
  /// for, since it opens nothing else. Null: a sender that had to be sealed
  /// could not be, and the leg must not be offered.
  Future<List<String>?> _sealShareLeg(
      ScreenShareService leg, String peerId) async {
    final pc = leg.pc;
    final listed = pc == null ? const <RTCRtpSender>[] : await pc.getSenders();
    final senders = cryptorTargets(listed, (RTCRtpSender s) => s.senderId,
        (RTCRtpSender s) => s.track);
    final kinds = {for (final s in senders) _shareKind(s.track)};
    final Set<String> want;
    final String why;
    if (state.sframeKey.isEmpty) {
      want = const {};
      why = 'the call has no key';
    } else if (_peerMarksShares == false) {
      want = kinds.difference(_oldViewerHolds);
      why = 'its 0.15.0 viewer keeps the decryptor of an earlier leg';
    } else {
      want = kinds;
      why = 'it carries no media';
    }
    if (want.isEmpty) {
      _callLog('[HOLLOW-CALL] Share leg to $peerId unsealed: $why');
      _shareLegKinds[leg] = const [];
      return const [];
    }
    final fc = await _shareCryptor();
    if (fc == null) {
      _callLog('[HOLLOW-CALL] Share leg to $peerId not sealed: no cryptors');
      return null;
    }
    final name = _shareLegName(leg, peerId);
    final sealed = <String>[];
    for (final sender in senders) {
      final kind = _shareKind(sender.track);
      if (!want.contains(kind)) continue;
      final as = _cryptorKind(kind, sealed.where((k) => k == kind).length);
      await fc.enableForSender(name, sender, kind: as);
      if (!fc.encrypts(name, sender, kind: as)) {
        _callLog('[HOLLOW-CALL] Share leg to $peerId not sealed: the $as '
            'cryptor could not be made (senders: '
            '${senders.map((s) => '${s.senderId}/${s.track?.kind}').join(', ')})');
        return null;
      }
      sealed.add(kind);
    }
    await fc.setKeyIndexForPeer(name, 0);
    final sealedKinds = sealed.toSet();
    _callLog('[HOLLOW-CALL] Share leg to $peerId sealed: '
        '${sealedKinds.join(', ')} (${sealed.length} of ${listed.length} '
        'listed senders)${sealedKinds.length < kinds.length ? ' (unsealed: '
            '${kinds.difference(sealedKinds).join(', ')}, $why)' : ''}');
    return _shareLegKinds[leg] = sealedKinds.toList();
  }

  /// Opens [leg]'s receivers as its sharer sealed them: the kinds a marking
  /// sharer named in [named], else the kinds a 0.15.0 sharer held no cryptor
  /// for before this leg ([oldSharerHeld]). False: a receiver that had to be
  /// opened could not be.
  Future<bool> _openShareLeg(
      ScreenShareService leg, String peerId, Set<String>? named,
      {required Set<String> oldSharerHeld}) async {
    final pc = leg.pc;
    final receivers = cryptorTargets(
        pc == null ? const <RTCRtpReceiver>[] : await pc.getReceivers(),
        (RTCRtpReceiver r) => r.receiverId,
        (RTCRtpReceiver r) => r.track);
    final kinds = {for (final r in receivers) _shareKind(r.track)};
    final Set<String> want;
    if (named != null) {
      want = named.intersection(kinds);
    } else if (state.sframeKey.isEmpty) {
      want = const {};
    } else {
      want = kinds.difference(oldSharerHeld);
    }
    if (want.isEmpty) {
      _shareLegKinds[leg] = const [];
      _callLog('[HOLLOW-CALL] Share leg from $peerId unsealed: '
          '${named != null ? 'its sharer sealed nothing' : 'a 0.15.0 sharer '
              'seals only its first leg'}');
      return true;
    }
    final fc = await _shareCryptor();
    if (fc == null) return false;
    final name = _shareLegName(leg, peerId);
    final opened = <String>[];
    for (final receiver in receivers) {
      final kind = _shareKind(receiver.track);
      if (!want.contains(kind)) continue;
      final as = _cryptorKind(kind, opened.where((k) => k == kind).length);
      await fc.enableForReceiver(name, receiver, kind: as);
      if (!fc.decrypts(name, receiver, kind: as)) {
        _callLog('[HOLLOW-CALL] Share leg from $peerId not opened: the $as '
            'decryptor could not be made (receivers: '
            '${receivers.map((r) => '${r.receiverId}/${r.track?.kind}').join(', ')})');
        return false;
      }
      opened.add(kind);
    }
    await fc.setKeyIndexForPeer(name, 0);
    _shareLegKinds[leg] = opened.toSet().toList();
    _callLog('[HOLLOW-CALL] Share leg from $peerId opened: ${want.join(', ')}');
    return true;
  }

  /// Closes the leg of our own DM share. The voice redirect waits for it: the
  /// leg may end a capture of the whole computer.
  Future<void> _closeShareLeg(ScreenShareService? leg) =>
      _dmCapturing(() => _endShareLeg(leg));

  /// Closes the leg of the share we watch, which holds no redirect: nobody
  /// would ask for that again once it closed.
  Future<void> _closeWatchedLeg(ScreenShareService? leg) => _endShareLeg(leg);

  /// Closes a DM share leg, then drops the cryptors only it used: after the
  /// close, so no frame of it leaves unsealed.
  Future<void> _endShareLeg(ScreenShareService? leg) async {
    if (leg == null) return;
    final filed = _shareLegSounds[leg];
    _shareLegSounds[leg] = null;
    // One already ended with the share is not ended twice.
    final sound = _dmSounds.remove(filed) ? filed : null;
    // Asked for before the leg's own close: none of our sound outlasts it.
    final silenced = sound?.stop();
    try {
      await leg.close();
    } finally {
      await silenced;
      await sound?.dispose();
      final name = _shareLegNames[leg];
      final cryptors = _shareCryptors;
      if (name != null && cryptors != null) {
        try {
          await (await cryptors)?.disableForPeer(name);
        } catch (_) {}
      }
    }
  }

  Future<void> _endDmSounds() => _dmCapturing(() async {
        final sounds = _dmSounds.toList();
        _dmSounds.clear();
        for (final sound in sounds) {
          await sound.stop();
          await sound.dispose();
        }
      });

  /// A media rebuild replaces the voice cryptors on both ends. A 0.15.0 peer
  /// keeps its share cryptors in that same service, so its share legs go
  /// unsealed and it seals afresh after: ours follow, and the legs are offered
  /// or watched again once the rebuilt session connects. A marking peer keeps
  /// its share cryptors apart, as we do, and nothing moves. [ours]: we sent
  /// the `media_restart`, so answers and offers already on their way predate
  /// it.
  void _shareLegsFollowRebuild({required bool ours}) {
    if (_peerMarksShares == true) return;
    _oldViewerHolds.clear();
    _oldSharerHolds.clear();
    _shareLegsStale = true;
    if (ours) {
      _answersPredateOurRebuild = true;
      _offersPredateOurRebuild = true;
      _rebuildAnswerAwaited = true;
      _peerSessionBeforeRebuild = _peerVoiceSession;
    }
    // Not heard from yet (our first offer unanswered): a marking viewer keeps
    // waiting to decrypt, so the seals stay. A 0.15.0 one sees the leg frozen
    // until it is offered again: never plaintext into a decryptor.
    if (_peerMarksShares == null) return;
    // The watched leg's decryptor goes: its failures no longer count.
    _cancelDecryptTimers();
    final cryptors = _shareCryptors;
    if (cryptors == null) return;
    for (final leg in [_outgoingScreenShare, _incomingScreenShare]) {
      final name = leg == null ? null : _shareLegNames[leg];
      if (name == null) continue;
      unawaited(cryptors
          .then((fc) => fc?.disableForPeer(name))
          .catchError((Object _) {}));
    }
  }

  /// Once a rebuilt session connects: the share legs a rebuild beside a
  /// 0.15.0 peer left unsealed are offered or watched again, sealed afresh.
  /// A peer that has since shown it marks kept its share cryptors, and so did
  /// we: its legs stay.
  void _rebuildStaleShareLegs() {
    if (!_shareLegsStale) return;
    _shareLegsStale = false;
    if (_peerMarksShares == true) return;
    if (state.isScreenSharing && _dmPeerWantsShare) {
      _callLog('[HOLLOW-CALL] Offering our share again after the media rebuild');
      unawaited(_sendDmScreenOffer().catchError((Object _) {}));
    }
    if (state.watchingRemoteShare) {
      _callLog('[HOLLOW-CALL] Watching the share again after the media rebuild');
      unawaited(_rewatchRemoteShare().catchError((Object _) {}));
    }
  }

  /// The sound of the share we watch does not open on its leg: watched again
  /// without it, which brings it over the data channel. Once a share, and
  /// beside the three re-watches, or a spent count would leave it silent.
  void _dropShareTrack(String what) {
    if (_shareTrackOff || !state.watchingRemoteShare) return;
    _shareTrackOff = true;
    _callLog('[HOLLOW-CALL] The share we watch $what; watching it again with '
        'its sound over the data channel');
    unawaited(_rewatchRemoteShare().catchError((Object _) {}));
  }

  /// Set until the share we watch ends, see [_dropShareTrack].
  bool _shareTrackOff = false;

  bool get _takesShareTrack => ShareSoundSupport.canPlay && !_shareTrackOff;

  Future<void> _rewatchRemoteShare() async {
    await stopWatchingRemoteScreenShare();
    await watchRemoteScreenShare();
  }

  /// Share decryptors stay off the voice heal ladder: the watched leg's
  /// decryptor failing past [shareDecryptGrace] watches the share again
  /// (fresh legs both ends), at most three times a share.
  void _onShareCryptorState(
      String name, String kind, bool isReceiver, FrameCryptorState st) {
    if (!isReceiver) {
      final out = _outgoingScreenShare;
      if (out != null && _shareLegNames[out] == name) _shareTxState = st;
      return;
    }
    final leg = _incomingScreenShare;
    if (leg == null || _shareLegNames[leg] != name) return;
    _shareRxState = st;
    if (!FrameCryptorService.isFailureState(st)) {
      _shareDecryptTimers.remove(kind)?.cancel();
      return;
    }
    _shareDecryptTimers[kind] ??= Timer(shareDecryptGrace, () {
      _shareDecryptTimers.remove(kind);
      if (!identical(leg, _incomingScreenShare) ||
          !state.watchingRemoteShare) {
        return;
      }
      if (kind == kShareSoundKind) {
        _dropShareTrack('has a sound that does not decrypt');
        return;
      }
      if (_shareRewatches >= 3) {
        _callLog('[HOLLOW-CALL] The share we watch still fails to decrypt; '
            'not watching it again');
        return;
      }
      _shareRewatches++;
      _callLog('[HOLLOW-CALL] The share we watch fails to decrypt; watching '
          'it again');
      unawaited(_rewatchRemoteShare().catchError((Object _) {}));
    });
  }

  Uint8List _hexToBytes(String hex) {
    final result = Uint8List(hex.length ~/ 2);
    for (var i = 0; i < result.length; i++) {
      result[i] = int.parse(hex.substring(i * 2, i * 2 + 2), radix: 16);
    }
    return result;
  }
}

final callProvider =
    NotifierProvider<CallNotifier, CallState>(CallNotifier.new);

/// Which DM call source is focused (big tile) in the screen-share view:
/// `peerId` names the peer, `type` is 'screen' or 'camera', null means no
/// explicit focus. A provider so the switcher pill and the big tile share it.
class DmFocusedSource {
  final String? peerId;
  final String? type; // 'screen' | 'camera'
  const DmFocusedSource({this.peerId, this.type});
  const DmFocusedSource.none() : peerId = null, type = null;
}

final focusedDmSourceProvider =
    StateProvider<DmFocusedSource>((_) => const DmFocusedSource.none());

/// DM share view mode (issue #38): all sources as a tile grid instead of
/// one focused source full-bleed. UI-only, session-sticky like the focus.
final dmShareGridViewProvider = StateProvider<bool>((_) => false);

/// What a DM call does to a meeting the person hosts: they step out and it runs
/// on, or it ends for everyone.
enum HostMeetingChoice { stepOut, endForEveryone }

/// Whether we host the meeting whose voice room we sit in.
bool hostsActiveMeeting(ProviderRead read) =>
    inActiveConferenceCallOf(read) && read(conferenceProvider).isHost;

/// The voice leave before a DM call. A meeting guest leaves the meeting itself,
/// since a bare voice leave strands it; the host does what [hostMeeting] says.
Future<void> leaveVoiceForDmCall(ProviderRead read,
    {HostMeetingChoice hostMeeting = HostMeetingChoice.stepOut}) {
  if (inActiveConferenceCallOf(read)) {
    final conference = read(conferenceProvider.notifier);
    if (!read(conferenceProvider).isHost) return conference.leaveMeeting();
    return hostMeeting == HostMeetingChoice.endForEveryone
        ? conference.endMeeting()
        : conference.stepOut();
  }
  return read(voiceChannelProvider.notifier).leaveChannel();
}

/// Hangs up every live call before the app ends itself (the shell hands it to
/// `runBeforeAppExit`), so the people in it hear a hangup rather than a
/// connection that just stops (#146). A meeting host steps out. Bounded: a
/// teardown that wedges never holds the exit up.
Future<void> hangUpBeforeExit(ProviderRead read,
    {Duration limit = const Duration(seconds: 3)}) async {
  final steps = <Future<void>>[
    if (read(callProvider).status != CallStatus.idle)
      read(callProvider.notifier).endCall(),
    if (read(voiceChannelProvider).inVoiceSession) leaveVoiceForDmCall(read),
  ];
  if (steps.isEmpty) return;
  try {
    await Future.wait(steps).timeout(limit);
  } catch (_) {}
}
