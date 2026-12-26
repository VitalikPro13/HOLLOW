import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

import 'package:hollow/src/core/providers/camera_blur_provider.dart';
import 'package:hollow/src/core/providers/camera_quality_provider.dart';
import 'package:hollow/src/core/providers/relay_denial_provider.dart';
import 'package:hollow/src/core/providers/relay_status_provider.dart';
import 'package:hollow/src/core/providers/sibling_call_provider.dart';
import 'package:hollow/src/core/providers/audio_route_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/viewer_display.dart';
import 'package:hollow/src/core/providers/forwarder_info_provider.dart';
import 'package:hollow/src/core/providers/ice_config_provider.dart';
import 'package:hollow/src/core/providers/no_turn_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/link_health_provider.dart';
import 'package:hollow/src/core/providers/call_delay_provider.dart';
import 'package:hollow/src/core/providers/media_route_provider.dart';
import 'package:hollow/src/core/services/call_audio_hold.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/core/services/realtime_session_flag.dart';
import 'package:hollow/src/core/services/voice_chain_native.dart';
import 'package:hollow/src/core/providers/phone_away_provider.dart';
import 'package:hollow/src/core/providers/recording_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/speaking_provider.dart';
import 'package:hollow/src/core/providers/voice_level_provider.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/audio_route.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/core/mute_deafen.dart';
import 'package:hollow/src/core/voice_seat.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/ice_privacy.dart' as ice_privacy;
import 'package:hollow/src/core/services/ice_route_probe.dart';
import 'package:hollow/src/core/services/macos_version.dart';
import 'package:hollow/src/core/services/mac_sck_screen_audio_capturer.dart';
import 'package:hollow/src/core/services/mobile_screen_audio_capturer.dart';
import 'package:hollow/src/core/services/screen_audio_capturer.dart';
export 'package:hollow/src/core/services/screen_audio_capturer.dart'
    show ShareAudioCapture, ShareAudioCaptureStarter;
import 'package:hollow/src/core/services/screen_audio_receiver.dart';
import 'package:hollow/src/core/services/share_audio_level.dart';
import 'package:hollow/src/core/services/share_frame_rate.dart';
import 'package:hollow/src/core/services/share_sound.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/core/services/share_sframe.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/dialogs/no_turn_dialog.dart';

/// Log to hollow_debug.log; console-only when the FFI isn't up (tests).
void _vcLog(String msg) {
  debugPrint(msg);
  try {
    network_api.logFromDart(message: msg).catchError((_) {});
  } catch (_) {}
}

/// Audio state for a peer in a voice channel.
class PeerAudioState {
  final bool isMuted;
  final bool isDeafened;

  const PeerAudioState({this.isMuted = false, this.isDeafened = false});
}

/// Immutable state for voice channel participation.
class VoiceChannelState {
  /// Map: server_id -> channel_id -> `Set<peer_id>`
  final Map<String, Map<String, Set<String>>> participants;

  /// The voice channel the local user is currently in (null = not in any).
  final String? currentServerId;
  final String? currentChannelId;
  final String? currentChannelName;

  final bool isMuted;

  /// Whether the local user is deafened (muted + no audio output).
  final bool isDeafened;

  final Map<String, PeerAudioState> peerAudioStates;

  // Speaking (VAD) state lives in vcSpeakingProvider, not here: it flips
  // 1-4x/sec per talker and would rebuild every voiceChannelProvider watcher.

  /// Per-peer volume overrides (peer_id -> 0.0-2.0).
  final Map<String, double> peerVolumes;

  /// Current voice mode: "mesh" or "gossip".
  final String voiceMode;

  /// Gossip neighbors for the current voice channel (gossip mode only).
  final Set<String> gossipNeighbors;

  final DateTime? joinedAt;

  final bool isScreenSharing;

  /// Quality label for the local screen share (e.g. "1080p60"). Null when not sharing.
  final String? screenShareLabel;

  final Map<String, bool> peerScreenSharing;

  final Map<String, String> peerScreenShareLabels;

  /// Which sharer is displayed full-bleed (null = none).
  final String? focusedScreenSharePeerId;

  /// Type of the focused source in mixed mode: 'screen' or 'camera'.
  final String focusedSourceType;

  /// Remote sharers we explicitly opted into watching (issue #38): a share
  /// never streams to us until its peer id is here; the rest is just the badge.
  final Set<String> watchingScreenShares;

  /// Shares we asked to receive at SOURCE quality. OFF by default: the sharer
  /// otherwise clamps to our display resolution, and the opt-in is never sticky.

  /// Desktop-only: a tile grid of all sources instead of one full-bleed.
  final bool isGridView;

  final bool isCameraOn;

  /// Local camera facing (true = front). Local previews mirror only the
  /// front camera — a mirrored back camera shows text reversed.
  final bool isFrontCamera;

  final Map<String, bool> peerCameraOn;

  /// Who asked to watch OUR share (DEVICE ids), so the share can say who is
  /// watching. Mirrors the notifier's private offer set.
  final Set<String> shareWatchers;

  /// Mobile audio route: true = loudspeaker, false = earpiece.
  final bool isSpeakerOn;

  /// We sit in the server's AFK room (#109): no microphone is open here and no one is
  /// heard, whatever the mute says.
  final bool isSilent;

  /// The server just named the room we sit in its AFK room: it turns silent in a moment.
  final bool fallsSilent;

  /// On the way from one room to the next (#109): for a moment we sit in none, yet the
  /// person's voice session goes on, and [isMuted] and [isDeafened] are what they arrive
  /// with.
  final bool changingRoom;

  const VoiceChannelState({
    this.participants = const {},
    this.currentServerId,
    this.currentChannelId,
    this.currentChannelName,
    this.isMuted = false,
    this.isDeafened = false,
    this.peerAudioStates = const {},
    this.peerVolumes = const {},
    this.voiceMode = 'mesh',
    this.gossipNeighbors = const {},
    this.joinedAt,
    this.isScreenSharing = false,
    this.screenShareLabel,
    this.peerScreenSharing = const {},
    this.peerScreenShareLabels = const {},
    this.focusedScreenSharePeerId,
    this.focusedSourceType = 'screen',
    this.watchingScreenShares = const {},
    this.isGridView = false,
    this.isCameraOn = false,
    this.isFrontCamera = true,
    this.peerCameraOn = const {},
    this.shareWatchers = const {},
    this.isSpeakerOn = false,
    this.isSilent = false,
    this.fallsSilent = false,
    this.changingRoom = false,
  });

  Set<String> getParticipants(String serverId, String channelId) {
    return participants[serverId]?[channelId] ?? {};
  }

  /// The entry in a channel's participant set that is US, in the id form THAT
  /// SET uses, or null when we're genuinely not in the channel. The sets are
  /// keyed by ROUTABLE DEVICE id, so a bare master test never matches.
  String? selfParticipantId(
    String serverId,
    String channelId, {
    required String master,
    String? device,
  }) {
    for (final p in getParticipants(serverId, channelId)) {
      if (p == master || (device != null && device.isNotEmpty && p == device)) {
        return p;
      }
    }
    return null;
  }

  bool get isInVoiceChannel => currentChannelId != null;

  /// In a room or on the way to the next one: what a person takes for being in voice. For
  /// everything that must not end and start again in the middle of a move.
  bool get inVoiceSession => isInVoiceChannel || changingRoom;

  /// What a mute and a deafen show: in the AFK room both are on, whatever the person set.
  bool get showsMuted => isMuted || isSilent;
  bool get showsDeafened => isDeafened || isSilent;

  /// Get audio state for a peer (returns default if unknown).
  PeerAudioState getPeerAudioState(String peerId) {
    return peerAudioStates[peerId] ?? const PeerAudioState();
  }

  /// Get saved volume for a peer (default 1.0).
  double getPeerVolume(String peerId) => peerVolumes[peerId] ?? 1.0;

  bool get isWatchingAnyShare => watchingScreenShares.isNotEmpty;

  /// Whether the share surface shows: we're sharing, or watching an opted-in share.
  bool get showsShareSurface => isScreenSharing || isWatchingAnyShare;

  List<String> get unwatchedRemoteShares => [
        for (final e in peerScreenSharing.entries)
          if (e.value && !watchingScreenShares.contains(e.key)) e.key,
      ];

  bool get isCameraActive =>
      isCameraOn ||
      peerCameraOn.values.any((v) => v);

  VoiceChannelState copyWith({
    Map<String, Map<String, Set<String>>>? participants,
    String? currentServerId,
    String? currentChannelId,
    String? currentChannelName,
    bool? isMuted,
    bool? isDeafened,
    Map<String, PeerAudioState>? peerAudioStates,
    Map<String, double>? peerVolumes,
    String? voiceMode,
    Set<String>? gossipNeighbors,
    DateTime? joinedAt,
    bool? isScreenSharing,
    String? screenShareLabel,
    bool clearScreenShareLabel = false,
    Map<String, bool>? peerScreenSharing,
    Map<String, String>? peerScreenShareLabels,
    String? focusedScreenSharePeerId,
    bool clearFocusedSharer = false,
    bool clearCurrent = false,
    String? focusedSourceType,
    Set<String>? watchingScreenShares,
    bool? isGridView,
    bool? isCameraOn,
    bool? isFrontCamera,
    Map<String, bool>? peerCameraOn,
    Set<String>? shareWatchers,
    bool? isSpeakerOn,
    bool? isSilent,
    bool? fallsSilent,
    bool? changingRoom,
  }) {
    return VoiceChannelState(
      participants: participants ?? this.participants,
      currentServerId:
          clearCurrent ? null : (currentServerId ?? this.currentServerId),
      currentChannelId:
          clearCurrent ? null : (currentChannelId ?? this.currentChannelId),
      currentChannelName:
          clearCurrent ? null : (currentChannelName ?? this.currentChannelName),
      isMuted: isMuted ?? (clearCurrent ? false : this.isMuted),
      isDeafened: isDeafened ?? (clearCurrent ? false : this.isDeafened),
      peerAudioStates: clearCurrent
          ? const {}
          : (peerAudioStates ?? this.peerAudioStates),
      peerVolumes: clearCurrent
          ? const {}
          : (peerVolumes ?? this.peerVolumes),
      voiceMode: clearCurrent
          ? 'mesh'
          : (voiceMode ?? this.voiceMode),
      gossipNeighbors: clearCurrent
          ? const {}
          : (gossipNeighbors ?? this.gossipNeighbors),
      joinedAt: clearCurrent
          ? null
          : (joinedAt ?? this.joinedAt),
      isScreenSharing: clearCurrent
          ? false
          : (isScreenSharing ?? this.isScreenSharing),
      screenShareLabel: clearCurrent || clearScreenShareLabel
          ? null
          : (screenShareLabel ?? this.screenShareLabel),
      peerScreenSharing: clearCurrent
          ? const {}
          : (peerScreenSharing ?? this.peerScreenSharing),
      peerScreenShareLabels: clearCurrent
          ? const {}
          : (peerScreenShareLabels ?? this.peerScreenShareLabels),
      focusedScreenSharePeerId: clearCurrent || clearFocusedSharer
          ? null
          : (focusedScreenSharePeerId ?? this.focusedScreenSharePeerId),
      focusedSourceType: clearCurrent
          ? 'screen'
          : (focusedSourceType ?? this.focusedSourceType),
      watchingScreenShares: clearCurrent
          ? const {}
          : (watchingScreenShares ?? this.watchingScreenShares),
      isGridView: clearCurrent
          ? false
          : (isGridView ?? this.isGridView),
      isCameraOn: clearCurrent
          ? false
          : (isCameraOn ?? this.isCameraOn),
      isFrontCamera: clearCurrent
          ? true
          : (isFrontCamera ?? this.isFrontCamera),
      peerCameraOn: clearCurrent
          ? const {}
          : (peerCameraOn ?? this.peerCameraOn),
      shareWatchers: clearCurrent
          ? const {}
          : (shareWatchers ?? this.shareWatchers),
      isSpeakerOn:
          isSpeakerOn ?? (clearCurrent ? false : this.isSpeakerOn),
      isSilent: clearCurrent ? false : (isSilent ?? this.isSilent),
      fallsSilent: clearCurrent ? false : (fallsSilent ?? this.fallsSilent),
      changingRoom: changingRoom ?? (clearCurrent ? false : this.changingRoom),
    );
  }
}

class _ShareAudioAdapter implements ShareAudioCapture {
  _ShareAudioAdapter(this._isActive, this._stop);
  final bool Function() _isActive;
  final Future<void> Function() _stop;

  @override
  bool get isActive => _isActive();

  @override
  Future<void> stop() => _stop();
}

/// Sharer-side state for ONE forwarder serving our share: the VPS forwarder
/// or a promoted viewer-peer forwarder, each with its own single ingest leg.
class _FwdBranch {
  _FwdBranch(this.forwarderId, {required this.isPeer});

  final String forwarderId;

  /// True = a promoted viewer-peer forwarder: its own display is downstream
  /// viewer #0, and its remote capacity is [VoiceChannelNotifier.maxPeerForwarderLegs].
  final bool isPeer;

  /// REMOTE downstream viewers served through this branch; a peer branch's own
  /// display is not here (local leg) but is on the allowlist and in the cap.
  final Set<String> viewers = {};

  ScreenShareService? ingest;

  /// The ingest whose offer left, sealed: only that one takes an answer.
  ScreenShareService? offered;

  /// The ingest carries 2 simulcast layers (rid f/q) and the engine selects
  /// per-viewer; decided at ingest creation, drives the register's low_viewers.
  bool simulcast = false;

  /// Audience members ever registered for the low layer and still here. An
  /// attached egress keeps the layer it was given, so q encodes while any of
  /// them remains, and only then (else it costs the full layer its bitrate).
  final Set<String> lowRiders = {};

  /// Tears the idle branch down ~30 s after its last viewer leaves.
  Timer? linger;
}

class VoiceChannelNotifier extends Notifier<VoiceChannelState> {
  static const int maxScreenShareOutgoing = 15;
  static const int maxScreenShareIncoming = 10;

  /// Direct per-viewer PCs before further step-3-capable viewers go through
  /// branches. SOFT: with no branch rung the viewer still gets a direct PC.
  static const int maxDirectShareCopies = 1;

  /// Most forwarder refusals we answer per watched share; past them a refusal
  /// walks the failure ladder, so a sharer naming forwarder after forwarder
  /// cannot keep us answering.
  static const int maxAssignRefusals = 8;

  VoiceChannelService? _service;

  final Map<String, ScreenShareService> _outgoingScreenShares = {};

  final Map<String, ScreenShareService> _incomingScreenShares = {};

  /// The member each DIRECT incoming share leg runs to, by originator: the
  /// peer its policy was judged on.
  final Map<String, String> _incomingShareDeliverer = {};

  /// Early ICE candidates that arrived before the service was created.
  /// Key: "incoming:peerId" or "outgoing:peerId"
  final Map<String, List<Map<String, dynamic>>> _earlyScreenIce = {};

  /// Peers that requested to watch OUR share via screen_watch (issue #38).
  /// We only ever send a screen offer to peers in this set.
  final Set<String> _watchers = {};

  /// Publishes [_watchers] to [VoiceChannelState.shareWatchers] after a change.
  void _syncWatchers() {
    if (setEquals(state.shareWatchers, _watchers)) return;
    state = state.copyWith(shareWatchers: Set.unmodifiable(_watchers));
  }

  /// Per-watcher display resolution from screen_watch: clamps THAT viewer's
  /// stream to their monitor. Absent / 0x0 = unknown (old client) = no clamp.
  final Map<String, ({int w, int h})> _watcherDisplays = {};

  /// Peers whose audio PC reached connected: the precondition for a screen offer.
  final Set<String> _audioConnectedPeers = {};

  /// Viewer-side "offer never came" timeouts, keyed by sharer peer id.
  final Map<String, Timer> _watchConnectTimers = {};

  /// Our share session's stream id, riding `origin.stream`; minted per share.
  String? _shareSessionId;

  /// The id we self-attribute shares under: our ROUTABLE device peer id.
  String? _shareOriginPeer;

  /// Per-ORIGINATOR record of who DELIVERED their stream plus its wire metadata
  /// (deliverer == originator on direct legs); echoed on answers/ICE.
  final Map<String, ({String deliverer, String kind, String stream})>
      _incomingShareOrigins = {};

  /// Sharer side: one forwarder BRANCH per forwarder peer id, each with ONE
  /// ingest leg; branch viewers hold no per-viewer PC and skip the 15-cap.
  final Map<String, _FwdBranch> _fwdBranches = {};

  /// Sharer side: per-watcher route hint, forwarding capability and privacy
  /// flags from their screen_watch. Candidates = fwd_capable && route ==
  /// 'direct'; relayPrivate viewers only ever route through operator infra.
  final Map<
          String,
          ({
            String route,
            bool fwdCapable,
            bool relayPrivate,
            bool fwdSimulcast,
            bool audioTrack,
          })>
      _watcherRoutes = {};

  /// Forwarders that FAILED for a viewer this share session; never re-assigned
  /// to the same viewer, and two failures mean the viewer goes direct.
  final Map<String, Set<String>> _viewerFwdFailures = {};

  /// Peer forwarders each viewer refused this share session (HOL-SEC-237):
  /// never named to that viewer again. Unlike a failure, a refusal costs no
  /// rung of the ladder; it is bounded by the watchers and branches we hold.
  final Map<String, Set<String>> _viewerFwdRefusals = {};

  /// Max REMOTE downstream viewers per viewer-peer forwarder (its display is free).
  static const int maxPeerForwarderLegs = 3;

  /// Viewer side: forwarder assignments by ORIGINATOR. fwd_* frames are honored
  /// ONLY for assigned origins from the assigned forwarder, which may be US.
  final Map<String, ({String forwarder, String kind, String stream})>
      _screenAssignments = {};

  /// Viewer side: forwarder fallback attempts per origin this watch session.
  /// Ladder = peer forwarder -> VPS forwarder -> direct+TURN, so two attempts.
  final Map<String, int> _fwdFallbackCount = {};

  /// Viewer side: forwarder refusals answered per origin this watch session,
  /// at most [maxAssignRefusals].
  final Map<String, int> _assignRefusals = {};

  /// Our ROUTABLE device peer id, cached for the self-assignment check.
  String? _myDevicePeerId;

  /// Origins whose SELF-attach already got its one bounded retry after an
  /// `unknown_stream` (the local attach can race the sharer's register).
  final Set<String> _selfAttachRetried = {};

  /// Per peer, whether its direct share descriptions name [kShareSframeMark]:
  /// false = a 0.15.0 build, which drops both directions of `screen:<peer>`
  /// when it closes either leg, so we rebuild the leg it left keyless (#194).
  final Map<String, bool> _shareMarks = {};

  /// Share decryptors that started failing, by origin: one that still fails
  /// after [shareDecryptGrace] re-watches its share.
  final Map<String, Timer> _shareDecryptGrace = {};

  /// Re-watches spent per share (at most 3 until it ends), so a share that
  /// never opens cannot loop.
  final Map<String, int> _shareRewatches = {};

  /// How long a 0.15.0 peer gets to finish its own drop before we rebuild:
  /// its signal handlers run un-awaited, so an offer landing first would be
  /// keyed and then dropped again.
  @visibleForTesting
  static Duration oldPeerDropSettle = const Duration(seconds: 2);

  /// How long a share decryptor may fail before its share is watched again.
  @visibleForTesting
  static Duration shareDecryptGrace = const Duration(seconds: 4);

  /// How long a watch waits for a share it was promised (an assignment, a
  /// fallback) to show before walking on.
  @visibleForTesting
  static Duration watchNoShow = const Duration(seconds: 20);

  /// Incoming legs we gave up on as blind (#202): they keep a renderer until
  /// a new leg replaces them, but never count as showing the share.
  final Expando<bool> _blindLegs = Expando('blind share legs');

  /// Whether [originPeer]'s share shows on a leg we have not given up on.
  bool _showsShare(String originPeer) {
    final leg = _incomingScreenShares[originPeer];
    return leg?.remoteRenderer != null && _blindLegs[leg!] != true;
  }

  /// Cached SFrame keys from MLS epoch changes, applied when the service is
  /// (re)created. channelId == null is the server-wide group key; a non-null one
  /// is a restricted channel's MLS SUBGROUP key and applies ONLY to that voice
  /// channel, so a non-qualifying member who never gets it cannot decode audio.
  final Map<String, ({int epoch, Uint8List key})> _sframeKeys = {};

  /// Cache key for an SFrame secret. A subgroup key is scoped to its channel; the
  /// server-group key uses a sentinel so it can't collide with any channel id.
  static String _sframeCacheKey(String serverId, String? channelId) =>
      '$serverId ${channelId ?? ''}';

  // SFrame heal ladder (issue #27): sustained MissingKey/DecryptionFailed
  // means we and the peer disagree on key material, so rather than playing
  // garbage forever the ladder re-applies, re-exports, then re-bootstraps MLS.

  /// Cryptor keys ('peer|kind|rx/tx') currently in a failure state → first seen.
  final Map<String, DateTime> _sframeFailures = {};

  final Map<String, ({int step, DateTime at})> _sframeHealProgress = {};

  /// Global cooldown for step 3 (MLS group surgery is expensive).
  DateTime? _lastSframeEscalateAt;

  /// Step-3 attempts per peer this session; after [_kMaxSframeEscalations] the
  /// ladder gives up, or an unhealable peer churns the server MLS group forever.
  final Map<String, int> _sframeEscalations = {};
  static const int _kMaxSframeEscalations = 2;

  Timer? _sframeHealTimer;

  /// MissingKey fast-path throttle: collapses a storm to one round-trip per peer.
  final Map<String, DateTime> _sframeMissingKeyPings = {};

  /// Keyless watchdog (issue #47 -> #27): with NO SFrame key no cryptors exist,
  /// so no cryptor-state callback ever arms the heal ladder and the identity
  /// transmits plaintext against peers' ciphertext. Ticks until the first key.
  Timer? _sframeKeylessTimer;
  DateTime? _sframeKeylessAskedAt;
  int _sframeKeylessTicks = 0;

  _RoomKeying? _roomKeying;

  /// Whether [channelId] is restricted, so only its own MLS subgroup's key may
  /// seal it. Asked of the node by server id: the channel list on screen is
  /// often another server's (HOL-SEC-316). A room nobody can look up counts as
  /// restricted, since the server-wide key opens it to every member.
  Future<bool> _roomHasOwnGroup(String serverId, String channelId) async {
    // A meeting is one group and in no channel list.
    if (serverId.startsWith('conf:')) return false;
    try {
      final channels = await ChannelListNotifier.fetchChannels(serverId);
      return channels[channelId]?.usesSubgroup ?? true;
    } catch (_) {
      return true;
    }
  }

  /// Puts the newest key of the current room's own group on its cryptors, or
  /// leaves them as they are while we hold none. [force] sets it again even
  /// when it is already on.
  ///
  /// One pass at a time: a call meanwhile makes that pass look again, so an
  /// answer from before a restriction never lands after it.
  Future<void> _keyRoom({bool force = false}) {
    final svc = _service;
    if (svc == null || !state.isInVoiceChannel) return Future.value();
    var keying = _roomKeying;
    if (keying == null || !identical(keying.service, svc)) {
      keying = _roomKeying = _RoomKeying(svc);
    }
    if (force) keying.applied = null;
    keying.again = true;
    return keying.pass ??= _runKeyRoom(keying);
  }

  Future<void> _runKeyRoom(_RoomKeying keying) async {
    final svc = keying.service;
    try {
      while (keying.again) {
        keying.again = false;
        final sid = state.currentServerId, cid = state.currentChannelId;
        if (sid == null || cid == null) return;
        final own = _sframeCacheKey(sid, cid);
        final ownGroup = await _roomHasOwnGroup(sid, cid);
        if (!identical(_service, svc)) return;
        if (keying.again ||
            state.currentServerId != sid ||
            state.currentChannelId != cid) {
          continue;
        }
        // The subgroup went with the restriction; a later one starts afresh.
        if (!ownGroup) _sframeKeys.remove(own);
        final held = _sframeKeys[ownGroup ? own : _sframeCacheKey(sid, null)];
        keying.missing = held == null;
        if (held == null) {
          debugPrint('[HOLLOW-VC] No key of its own yet for $cid, waiting');
          if (_sframeKeylessTimer == null) _armSframeKeylessWatchdog();
          continue;
        }
        if (identical(keying.applied, held.key)) continue;
        debugPrint('[HOLLOW-VC] SFrame key epoch=${held.epoch} '
            '(${ownGroup ? "subgroup $cid" : "server group"})');
        try {
          await svc.setSframeKey(held.epoch, Uint8List.fromList(held.key));
        } catch (e) {
          // Never the caller's: a join still dials, a newer key still lands.
          debugPrint('[HOLLOW-VC] Setting the room key failed: $e');
          keying
            ..applied = null
            ..missing = true;
          if (_sframeKeylessTimer == null) _armSframeKeylessWatchdog();
          continue;
        }
        // Before the audio starts there is nothing to key.
        if (svc.frameCryptor?.isEnabled == true) keying.applied = held.key;
      }
    } finally {
      // In step with the loop's last look: a call from here on starts a pass.
      keying.pass = null;
    }
  }

  /// The channels, labels or roles of [serverId] moved: the room we sit in may
  /// have become restricted, or open to everyone.
  Future<void> onServerAccessChanged(String serverId) async {
    if (state.currentServerId != serverId) return;
    unawaited(_followAfkRoom(serverId).catchError((_) {}));
    if (_service == null) return;
    final before = _roomKeying?.applied;
    await _keyRoom();
    if (!identical(_roomKeying?.applied, before)) await _sealShareLegs();
    // No new epoch announces a group we already hold, or one we never joined.
    if (_roomKeying?.missing == true) _sframeHealRust('', escalate: false);
  }

  /// Shared screen capture stream (captured once, shared across outgoing PCs).
  /// Every write is announced through [ShareCapture.noteOwnShare].
  MediaStream? _screenCaptureStreamValue;
  MediaStream? get _screenCaptureStream => _screenCaptureStreamValue;
  set _screenCaptureStream(MediaStream? capture) {
    _screenCaptureStreamValue = capture;
    ShareCapture.noteOwnShare(ShareOwner.room, capture);
  }

  RTCVideoRenderer? _localScreenPreviewRenderer;
  int _screenShareMaxWidth = 1920;
  int _screenShareMaxHeight = 1080;
  int _screenShareFps = 60;
  bool _screenShareAudio = false;
  int _screenSharePid = 0;
  int _screenShareHwnd = 0;
  ScreenContentProfile _screenShareProfile = ScreenContentProfile.motion;
  ScreenAudioReceiver? _screenAudioRenderer;

  /// The share's ONE audio capture, fanned out per packet over
  /// [shareAudioTargets]: one `[seq][opus]` stream serves every viewer, and on
  /// a phone the Rust Opus encoder is a process singleton anyway.
  ShareAudioCapture? _shareAudioCapture;

  /// The same sound as a track, for the direct legs of viewers that take it; it
  /// lives as long as the share, whatever its source. Null = every viewer hears
  /// the share over the data channel.
  ShareSound? _shareSound;

  /// The share whose sound track quit for good: it gets no other.
  String? _shareSoundGivenUp;

  /// Names the current capture; a packet from any other one is dropped.
  Object? _shareAudioToken;

  /// Restarts of a capture that died while its share is live.
  int _shareAudioRestarts = 0;
  static const int _maxShareAudioRestarts = 3;
  Timer? _shareAudioWatchdog;

  /// Test seam: replaces the platform capture.
  @visibleForTesting
  ShareAudioCaptureStarter? debugShareAudioStarter;

  /// Test seam: builds the direct per-viewer share leg.
  @visibleForTesting
  ScreenShareService Function()? debugDirectLegFactory;

  /// Test seam: builds a forwarder branch's ingest leg.
  @visibleForTesting
  ScreenShareService Function()? debugIngestLegFactory;

  /// Test seam: builds the leg a share we watch arrives on.
  @visibleForTesting
  ScreenShareService Function()? debugIncomingLegFactory;

  /// Test seam: re-offers the ingest to [forwarderId]'s branch.
  @visibleForTesting
  Future<void> debugReofferIngest(String forwarderId) =>
      _reofferIngest(_fwdBranches[forwarderId]!);

  /// Test seam: the first SFrame heal step for [peerId].
  @visibleForTesting
  Future<void> debugSframeHealReapply(String peerId) =>
      _sframeHealReapply(peerId);

  @visibleForTesting
  ScreenShareService? debugIncomingLeg(String originPeer) =>
      _incomingScreenShares[originPeer];

  @visibleForTesting
  ScreenShareService? debugDirectLeg(String viewer) =>
      _outgoingScreenShares[viewer];

  /// Entire-screen anti-echo (Windows): the voice-render child pid to EXCLUDE
  /// from screen-audio capture so the VC voices it plays aren't re-captured,
  /// and whether the redirect is armed. Armed once per share, reset on stop.
  int _screenShareExcludePid = 0;
  bool _voiceRedirectActive = false;

  /// Test seam: arms the redirect for every share, as a Windows entire-screen
  /// share with audio does.
  @visibleForTesting
  bool debugArmEveryShare = false;
  @visibleForTesting
  bool get debugVoiceRedirectArmed => _voiceRedirectActive;

  Timer? _screenTrackPoller;

  bool _leaving = false;

  /// The leave under way: a second caller waits for it, or it would join another room on
  /// top of the seat we still hold.
  Future<void>? _leaveInFlight;

  /// The tail of the room changes: a click, a move and AFK run one after another (#109).
  Future<void> _switches = Future.value();

  /// Bumped by each click on a room and each leave: the person's newest wish wins, over an
  /// older click still waiting and over any move.
  int _seatWish = 0;

  /// Completes when Rust says we sit in the room asked for, or are out of it.
  Completer<void>? _seatSettled;

  /// How many room changes run or wait for their turn.
  int _switchesLeft = 0;

  /// The room last asked for, until [state] says we sit there.
  ({String serverId, String channelId})? _asked;

  /// Rust said we sit in a room, and [onLocalJoined] is still on its way to say so in
  /// [state]: from here on a leave is about THAT room.
  bool _landing = false;

  /// Ends a session whose seat the node never confirms.
  Timer? _landingTimer;

  /// How long that takes. Long on purpose: a phone in the background that lets go of its
  /// call service gets no microphone back, a call left up a little longer costs nothing.
  @visibleForTesting
  static Duration landingWait = const Duration(seconds: 20);

  /// The room a change nobody clicked here is taking us to: a screen on the old room
  /// follows there instead of falling back to a chat (#109).
  String? movingTo;

  /// What the next seat is taken with. Kept when a newer click overtakes the change that
  /// carried it, or that click would arrive with an open mic.
  CarriedMic? _carried;

  /// Runs between the warning that our room became the AFK room and its silence.
  Timer? _silenceTimer;

  /// How long people talking in a room get before it turns into the silent AFK room.
  @visibleForTesting
  static Duration silenceNotice = const Duration(seconds: 10);

  /// Bumped by every join and every teardown. `onLocalJoined` is a long async
  /// bring-up the user can leave or hop straight through; a run that resumes
  /// on a stale generation must abandon its half-built service, not `_service!`.
  int _joinGen = 0;

  /// The call teardown in flight, if any. A later `joinChannel` awaits this so
  /// new PCs can't race the old mesh's native teardown (heap corruption on Linux).
  Future<void>? _teardownInFlight;

  /// Channel that was selected before joining the VC (restored on leave).
  String? preVcChannelId;

  RTCVideoRenderer? _localCameraRenderer;

  /// The person's last press on Camera in a room, answered or not; null before
  /// the first.
  bool? _cameraPressed;

  /// Nobody looks at this phone, so our camera is closed (R-ME-30).
  bool _phoneAway = false;

  /// The room (its service) whose camera comes on by itself once the person
  /// looks: never the next one, wherever somebody moved us meanwhile (#109).
  VoiceChannelService? _cameraWaitsIn;
  bool get _cameraWaits =>
      _cameraWaitsIn != null && identical(_cameraWaitsIn, _service);

  /// The rooms whose camera is being started, one entry per start.
  final List<VoiceChannelService> _cameraStarts = [];

  /// Our camera is off now and comes on without another press.
  bool get cameraComing => _cameraWaits || _cameraStarts.contains(_service);

  final Map<String, RTCVideoRenderer> _remoteCameraRenderers = {};

  /// Device-provider listeners registered once (the join path re-runs).
  bool _deviceListenersWired = false;

  @override
  VoiceChannelState build() {
    // The service snapshots its ICE config at join time, so updates are pushed in:
    // a TURN refresh or an Always-relay flip mid-channel would otherwise be lost.
    ref.listen<Map<String, dynamic>>(iceConfigProvider, (_, next) {
      _service?.iceServers = next;
    });
    ref.listen<Duration>(voicePollIntervalProvider, (_, next) {
      _service?.setPollInterval(next);
    });
    // Who we trust moved: a leg built direct to someone now relayed is rebuilt.
    ref.listen(legTrustRevisionProvider, (_, _) => _rejudgeLegs());
    ref.onDispose(() => _landingTimer?.cancel());
    ref.listen(phoneAwayProvider, (_, away) => _followPhone(away));
    _phoneAway = ref.read(phoneAwayProvider);
    return const VoiceChannelState();
  }

  /// Rebuilds relay-only every leg of this room built direct to a member the
  /// verdict now relays (HOL-SEC-237): voice legs, our share to a viewer, and
  /// a share we watch directly. A loosening waits for the next natural
  /// rebuild. Forwarder legs keep their own gates.
  @visibleForTesting
  void debugRejudgeLegs() => _rejudgeLegs();

  void _rejudgeLegs() {
    if (!state.isInVoiceChannel) return;
    _service?.rejudgeLegs().catchError((_) => const <String>[]);
    final ice = ref.read(iceConfigProvider.notifier);
    for (final e in _outgoingScreenShares.entries.toList()) {
      if (e.value.forwarderLeg || e.value.relayOnly) continue;
      if (!ice.relayOnlyWith(e.key)) continue;
      _vcLog('[HOLLOW-VC] Our share to ${e.key}: leg policy moved to '
          'relay-only, offering it again');
      unawaited(_sendScreenShareToPeer(e.key).catchError((_) {}));
    }
    for (final e in _incomingScreenShares.entries.toList()) {
      final deliverer = _incomingShareDeliverer[e.key];
      if (e.value.forwarderLeg || e.value.relayOnly || deliverer == null) {
        continue;
      }
      if (!ice.relayOnlyWith(deliverer)) continue;
      _vcLog('[HOLLOW-VC] Share of ${e.key}: leg policy moved to relay-only, '
          'watching it again');
      unawaited(() async {
        await stopWatchingScreenShare(e.key);
        await watchScreenShare(e.key);
      }().catchError((_) {}));
    }
  }

  /// Whether share audio arriving from [peerId] may play (HOL-SEC-058). Sharers
  /// send audio straight to each watcher, so only a share we asked to watch plays,
  /// never any other open data channel, and not beside the same sound on its leg.
  bool acceptsShareAudioFrom(String peerId) =>
      state.watchingScreenShares.contains(peerId) &&
      !(_incomingScreenShares[peerId]?.hearsSound ?? false);

  /// Live camera device switch: rebind the self-view to the fresh capture stream.
  Future<void> _applyCameraDevice(String? deviceId) async {
    final service = _service;
    if (service == null) return;
    try {
      final newStream = await service.setCameraDevice(deviceId);
      if (newStream != null && _localCameraRenderer != null) {
        _localCameraRenderer!.srcObject = newStream;
      }
    } catch (e) {
      debugPrint('[HOLLOW-VC] Camera device switch failed: $e');
    }
  }

  VoiceChannelService? get service => _service;

  /// Adopts a call's media without the native bring-up: the mesh, incoming
  /// shares, forwarder ingest legs (by forwarder id; [peerForwarders] names the
  /// promoted viewers among them), peers whose audio PC is up, the camera
  /// self-view and our own share's capture.
  @visibleForTesting
  void debugAdoptCall(
    VoiceChannelService mesh, {
    Map<String, ScreenShareService> incomingShares = const {},
    Map<String, ScreenShareService> forwarderIngests = const {},
    Set<String> peerForwarders = const {},
    Set<String> audioConnected = const {},
    RTCVideoRenderer? cameraRenderer,
    MediaStream? captureStream,
  }) {
    _service = mesh;
    _incomingScreenShares.addAll(incomingShares);
    forwarderIngests.forEach((forwarder, ingest) => _fwdBranches[forwarder] =
        _FwdBranch(forwarder, isPeer: peerForwarders.contains(forwarder))
          ..ingest = ingest
          ..offered = ingest);
    _audioConnectedPeers.addAll(audioConnected);
    _localCameraRenderer = cameraRenderer;
    _screenCaptureStream = captureStream;
  }

  /// Adopts our own running share without the capture bring-up: its origin,
  /// whether it carries audio, and direct legs already offered (by viewer).
  @visibleForTesting
  void debugAdoptShare({
    required String originPeer,
    bool shareAudio = false,
    Map<String, ScreenShareService> outgoingShares = const {},
  }) {
    if (!state.isScreenSharing) state = state.copyWith(isScreenSharing: true);
    _shareSessionId ??= 'debug-share';
    _shareOriginPeer = originPeer;
    _screenShareAudio = shareAudio;
    _outgoingScreenShares.addAll(outgoingShares);
  }

  RTCVideoRenderer? getScreenShareRenderer(String peerId) =>
      _incomingScreenShares[peerId]?.remoteRenderer;

  /// Video frames decoded so far on the leg bringing [originPeer]'s share,
  /// null without one. The fleet probe reads it twice to tell a live share
  /// from a frozen one, which no screenshot shows (#194).
  Future<int?> incomingShareFramesDecoded(String originPeer) async {
    final pc = _incomingScreenShares[originPeer]?.pc;
    if (pc == null) return null;
    try {
      for (final r in await pc.getStats()) {
        final kind = r.values['kind'] ?? r.values['mediaType'];
        if (r.type == 'inbound-rtp' && kind == 'video') {
          return (r.values['framesDecoded'] as num?)?.toInt();
        }
      }
    } catch (_) {}
    return null;
  }

  /// The local screen share self-preview renderer, tied to the capture stream
  /// so it works even when alone in the channel.
  RTCVideoRenderer? get localScreenShareRenderer =>
      _localScreenPreviewRenderer;

  RTCVideoRenderer? getCameraRenderer(String peerId) {
    final localPeerId = ref.read(identityProvider).peerId ?? '';
    if (peerId == localPeerId) return _localCameraRenderer;
    return _remoteCameraRenderers[peerId];
  }

  /// Returns true only for a peer NOT already in this channel's roster: a join
  /// arrives twice by design and a relay rejoin re-announces.
  bool onPeerJoined(String serverId, String channelId, String peerId) {
    final already =
        state.participants[serverId]?[channelId]?.contains(peerId) ?? false;
    final updated = _deepCopyParticipants();
    updated.putIfAbsent(serverId, () => {});
    updated[serverId]!.putIfAbsent(channelId, () => {});
    updated[serverId]![channelId] =
        {...updated[serverId]![channelId]!, peerId};
    state = state.copyWith(participants: updated);
    return !already;
  }

  void onPeerLeft(String serverId, String channelId, String peerId) {
    final updated = _deepCopyParticipants();
    updated[serverId]?[channelId]?.remove(peerId);
    if (updated[serverId]?[channelId]?.isEmpty ?? false) {
      updated[serverId]!.remove(channelId);
    }
    if (updated[serverId]?.isEmpty ?? false) {
      updated.remove(serverId);
    }
    final audioStates = Map.of(state.peerAudioStates)..remove(peerId);
    state = state.copyWith(participants: updated, peerAudioStates: audioStates);
  }

  /// Drop every REMOTE participant tracked under [serverId] (all channels).
  /// Conferences call this on meeting start/end/leave: a previous meeting's
  /// members linger otherwise, and restarting reuses the same `conf:x:main` key.
  void clearServerParticipants(String serverId) {
    if (!state.participants.containsKey(serverId)) return;
    final removed = state.participants[serverId]?.values
            .expand((peers) => peers)
            .toSet() ??
        const <String>{};
    final updated = _deepCopyParticipants()..remove(serverId);
    final audioStates = Map.of(state.peerAudioStates)
      ..removeWhere((peerId, _) => removed.contains(peerId));
    state = state.copyWith(participants: updated, peerAudioStates: audioStates);
  }

  /// Join a voice channel. If already in one, leave it first.
  /// One warning per join: every unreachable member trips the same give-up,
  /// and a toast per leg would bury the channel.
  bool _noTurnWarned = false;

  void _warnNoTurnOnce() {
    if (_noTurnWarned) return;
    if (ref.read(iceConfigProvider.notifier).hasTurnCredentials) return;
    _noTurnWarned = true;
    final overlay = hollowNavigatorKey.currentState?.overlay;
    if (overlay == null) return;
    HollowToast.show(
      overlay.context,
      'Could not reach some members directly. This relay has no TURN server, '
      'so voice needs a direct route.',
      type: HollowToastType.error,
      overlayState: overlay,
    );
  }

  void _showInfoToast(String message) {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      try {
        final overlay = hollowNavigatorKey.currentState?.overlay;
        if (overlay == null) return;
        HollowToast.show(overlay.context, message,
            type: HollowToastType.info, overlayState: overlay);
      } catch (e) {
        debugPrint('[HOLLOW-VC] toast failed: $e');
      }
    });
  }

  Future<void> joinChannel(String serverId, String channelId) async {
    // The relay refuses this server or meeting: no voice through it.
    if (ref.read(serverRelayDeniedProvider(serverId))) {
      _showInfoToast(serverId.startsWith('conf:')
          ? kMeetingDeniedText
          : kServerDeniedText);
      return;
    }
    // The server lives on another relay: nothing for it is sent from here.
    if (ref.read(serverElsewhereProvider(serverId)) != null) {
      _showInfoToast(kVoiceElsewhereText);
      return;
    }
    final elsewhere = ref.read(callElsewhereProvider);
    if (elsewhere != null) {
      _showInfoToast(callElsewhereReason(elsewhere));
      return;
    }
    if (!await ensureTurnForCallFromRef(ref)) return;
    final wish = ++_seatWish;
    await _oneSwitch(() async {
      if (wish != _seatWish) return;
      await _changeRoom(serverId, channelId,
          hand: SeatHand.own, stillWanted: () => wish == _seatWish);
    });
  }

  /// Takes this device from the room it sits in to [toChannel] of the same server, by
  /// someone else's move or because the person is away (#109). False when nothing was
  /// done: the person left, changed rooms or clicked another one meanwhile, or this
  /// device may not talk there now. Never a dialog: nobody asked for one.
  Future<bool> moveSeat({
    required String serverId,
    required String fromChannel,
    required String toChannel,
    required SeatHand hand,
    bool away = false,
  }) async {
    final wish = _seatWish;
    var moved = false;
    await _oneSwitch(() async {
      bool sitsThere() =>
          wish == _seatWish &&
          state.currentServerId == serverId &&
          state.currentChannelId == fromChannel;
      if (!sitsThere() ||
          fromChannel == toChannel ||
          serverId.startsWith('conf:') ||
          ref.read(serverRelayDeniedProvider(serverId)) ||
          ref.read(serverElsewhereProvider(serverId)) != null ||
          ref.read(callElsewhereProvider) != null ||
          (ref.read(alwaysRelayCallsProvider) &&
              ref.read(relayStatusProvider)?.turn == false)) {
        return;
      }
      movingTo = toChannel;
      try {
        moved = await _changeRoom(serverId, toChannel,
            hand: hand, away: away, stillWanted: () => wish == _seatWish);
      } finally {
        if (!moved) movingTo = null;
      }
    });
    return moved;
  }

  /// Runs [change] after every room change asked for before it.
  Future<void> _oneSwitch(Future<void> Function() change) {
    _switchesLeft++;
    final run = _switches
        .then((_) => _seatLanded())
        .then((_) => change())
        .whenComplete(() {
      _switchesLeft--;
      _endIfNowhere();
    });
    _switches = run.catchError((_) {});
    return run;
  }

  /// The person's voice session as the system sees it: the relay keeps a phone's socket,
  /// and Android the microphone. Held through a change of room, or a phone in the
  /// background could never open its microphone again.
  void _holdSession() {
    RealtimeSessionFlag.acquire('voice-channel');
    CallAudioHold.acquire('voice-channel');
  }

  void _endSession() {
    _landingTimer?.cancel();
    _landingTimer = null;
    _asked = null;
    RealtimeSessionFlag.release('voice-channel');
    CallAudioHold.release('voice-channel');
    if (!state.changingRoom) return;
    state = state.copyWith(changingRoom: false);
    if (!state.isInVoiceChannel) _resetSpeakerRoute();
  }

  /// A change of room that ended in none ends the session, as a leave does. Not while a
  /// seat, or a newer change, is still on its way.
  void _endIfNowhere() {
    if (_asked != null || _switchesLeft > 0) return;
    if (state.isInVoiceChannel) {
      // The old room's end is not told yet: it is then the end of voice.
      if (state.changingRoom) state = state.copyWith(changingRoom: false);
      return;
    }
    _carried = null;
    _endSession();
  }

  /// The ONE way this device changes its voice room, whoever asked: the old seat ends
  /// before the new one is taken, and the mic arrives as [micAfterSwitch] says. True when
  /// the new room was asked for.
  Future<bool> _changeRoom(
    String serverId,
    String channelId, {
    required SeatHand hand,
    bool away = false,
    required bool Function() stillWanted,
  }) async {
    _noTurnWarned = false;
    // Block if in a 1:1 call. Say so — a silent return reads as a dead
    // button (issue #49).
    final callState = ref.read(callProvider);
    if (callState.status != CallStatus.idle) {
      debugPrint('[HOLLOW-VC] Cannot join voice channel — in a call');
      if (hand == SeatHand.own) {
        _showInfoToast("You're in a call. Hang up to join a voice channel.");
      }
      return false;
    }

    // Don't build new PCs while a forced teardown's mesh is mid-dispose.
    final pending = _teardownInFlight;
    if (pending != null) {
      debugPrint('[HOLLOW-VC] joinChannel waiting for in-flight teardown');
      try {
        await pending;
      } catch (_) {}
    }

    _carried = _carried?.by(hand);
    if (state.isInVoiceChannel) {
      final silent = state.isSilent;
      final mic = micAfterSwitch(_micModel,
          hand: hand, fromSilent: silent, away: away);
      _carried = CarriedMic(mic, hand: hand, fromSilent: silent);
      _mutedBeforeDeafen = mic.mutedBeforeDeafen;
      // Shown from here on, or a press on the way would turn round what nobody saw.
      state = state.copyWith(
          changingRoom: true, isMuted: mic.muted, isDeafened: mic.deafened);
      await _leaveRoom();
      // A leave or another room clicked while the old one closed wins.
      if (!stillWanted()) return false;
    }

    // While a voice session is live the relay socket retries every second
    // instead of backing off toward thirty, so a blinking Wi-Fi is back fast;
    // a phone also stays visible and connected in the background. Taken only
    // now: a blocked join must not strand it.
    _holdSession();
    _seatSettled = Completer<void>();
    _asked = (serverId: serverId, channelId: channelId);
    _landingTimer?.cancel();
    _landingTimer = Timer(landingWait, () {
      _asked = null;
      _settleSeat();
      _endIfNowhere();
    });
    try {
      await network_api.voiceChannelJoin(
        serverId: serverId,
        channelId: channelId,
      );
    } catch (_) {
      // The end of this change ends the session.
      _asked = null;
      _settleSeat();
      rethrow;
    }
    return true;
  }

  /// Waits until Rust confirmed the seat we last asked for: [state] follows its word. A
  /// node that refused the join says nothing, so the wait ends by itself.
  Future<void> _seatLanded() async {
    final settled = _seatSettled;
    if (settled == null) return;
    await settled.future.timeout(seatWait, onTimeout: () {});
    if (identical(_seatSettled, settled)) _seatSettled = null;
  }

  @visibleForTesting
  static Duration seatWait = const Duration(seconds: 5);

  /// Completes once a room change under way is over, with [state] saying where we sit.
  Future<void> seatLanded() => _switches.then((_) => _seatLanded());

  void _settleSeat() {
    final settled = _seatSettled;
    _seatSettled = null;
    if (settled != null && !settled.isCompleted) settled.complete();
  }

  /// A share never follows us into another room: whatever is left of one, or
  /// a start still at its picker, ends before the new room hears of us.
  Future<void> _dropShareFromElsewhere() async {
    _shareSessionId = null;
    if (state.isScreenSharing) {
      await stopScreenShare();
      return;
    }
    final capture = _screenCaptureStream;
    final preview = _localScreenPreviewRenderer;
    _screenCaptureStream = null;
    _localScreenPreviewRenderer = null;
    await ShareCapture.close(capture, preview);
  }

  /// True once this join has been superseded (left, forced out, or joined
  /// elsewhere) while this bring-up was still walking its awaits.
  ///
  /// Closing [svc] here is only OUR job when another join replaced the field
  /// without a teardown: `_service == null` means a leave already owns it, and
  /// closing again is the double-dispose that corrupts the heap on Linux.
  Future<bool> _joinSuperseded(int gen, VoiceChannelService svc) async {
    if (gen == _joinGen && identical(_service, svc)) return false;
    debugPrint('[HOLLOW-VC] Join superseded mid-bring-up — dropping service');
    final replacement = _service;
    if (replacement != null && !identical(replacement, svc)) {
      try {
        await svc.closeAll();
      } catch (_) {}
    }
    return true;
  }

  /// Called after the local join event arrives to update state and start audio.
  Future<void> onLocalJoined(String serverId, String channelId) async {
    final seat = (serverId: serverId, channelId: channelId);
    // Another room was asked for since: the node leaves this one for it.
    if (_asked != null && _asked != seat) return;
    // A join this device did not start through joinChannel holds it too.
    _holdSession();
    _landing = true;
    _asked = seat;
    _landingTimer?.cancel();
    final gen = ++_joinGen;
    // Before the first await: what people in the new room say of themselves meanwhile
    // stays.
    state = state.copyWith(peerAudioStates: {});
    if (state.currentServerId != serverId ||
        state.currentChannelId != channelId) {
      await _dropShareFromElsewhere();
    }

    String? channelName = ref.read(channelListProvider)[channelId]?.name;
    if (channelName == null) {
      try {
        final channels = await crdt_api.getServerChannels(serverId: serverId);
        channelName = channels
            .where((c) => c.channelId == channelId)
            .firstOrNull
            ?.name;
      } catch (_) {}
    }

    final silent = await _isSilentRoom(serverId, channelId);
    if (gen != _joinGen) return;
    // A seat Rust names again without a leave keeps the mic it has.
    final carried = _carried ??
        (state.isInVoiceChannel
            ? CarriedMic(_micModel,
                hand: SeatHand.own, fromSilent: state.isSilent)
            : null);
    final mic = micOnLanding(carried, silent: silent);
    _carried = null;
    _mutedBeforeDeafen = mic.mutedBeforeDeafen;
    // A phone at someone's ear must not turn loud because they changed rooms.
    final startsLoud =
        _isMobile && !state.changingRoom && !state.isInVoiceChannel;
    state = state.copyWith(
      currentServerId: serverId,
      currentChannelId: channelId,
      currentChannelName: channelName ?? 'Voice',
      isMuted: mic.muted,
      isDeafened: mic.deafened,
      joinedAt: DateTime.now(),
      isSilent: silent == true,
      fallsSilent: false,
      changingRoom: false,
      isSpeakerOn: startsLoud ? true : null,
    );
    _landing = false;
    _asked = null;
    _settleSeat();

    // `duringCall` even though the mic isn't open yet (#55): the clip outlives
    // this line by half a second, by which point WebRTC owns the iOS session.
    SoundService.instance
        .play(HollowSound.joinVoice, duringCall: silent != true);

    if (silent == true) {
      // A seat named again while its mesh ran: nothing of it stays open here.
      if (_service != null) await _teardownCall();
      CallAudioHold.release('voice-channel');
      _myDevicePeerId ??= await network_api.getLocalDevicePeerId();
      _broadcastAudioState();
      return;
    }
    await _openMedia(serverId, channelId, gen);
  }

  /// Whether [channelId] is its server's AFK room; null when the setting cannot be read.
  Future<bool?> _isSilentRoom(String serverId, String channelId) async {
    if (serverId.startsWith('conf:')) return false;
    try {
      final afk = await crdt_api.serverAfkVoice(serverId: serverId);
      return afk != null && afk.channelId == channelId;
    } catch (e) {
      debugPrint('[HOLLOW-VC] The AFK room cannot be read: $e');
      return null;
    }
  }

  /// The server may have named, moved or cleared its AFK room: the one we sit in turns
  /// silent after a warning, or opens again with our mic shut. A setting that cannot be
  /// read changes nothing.
  Future<void> _followAfkRoom(String serverId) async {
    final channelId = state.currentChannelId;
    if (state.currentServerId != serverId || channelId == null) return;
    final silent = await _isSilentRoom(serverId, channelId);
    bool here() =>
        state.currentServerId == serverId &&
        state.currentChannelId == channelId;
    if (silent == null || !here()) return;
    if (!silent) {
      _silenceTimer?.cancel();
      _silenceTimer = null;
      if (state.fallsSilent) state = state.copyWith(fallsSilent: false);
      if (state.isSilent) {
        await _oneSwitch(() async {
          if (here()) _wakeRoom(serverId, channelId);
        });
      }
      return;
    }
    if (state.isSilent || _silenceTimer != null) return;
    state = state.copyWith(fallsSilent: true);
    _silenceTimer = Timer(silenceNotice, () {
      _silenceTimer = null;
      unawaited(_oneSwitch(() async {
        if (!here() || !state.fallsSilent || _leaving) return;
        await _silenceRoom();
      }).catchError((_) {}));
    });
  }

  /// Our seat stays, its media ends: the mic first, whatever else hangs or throws.
  Future<void> _silenceRoom() async {
    final camera = state.isCameraOn, sharing = state.isScreenSharing;
    state = state.copyWith(isSilent: true, fallsSilent: false);
    _service?.setMuted(true);
    await _teardownCall();
    // Somebody took the seat away or opened the room again meanwhile.
    if (!state.isInVoiceChannel || !state.isSilent) return;
    CallAudioHold.release('voice-channel');
    state = state.copyWith(isCameraOn: false, peerCameraOn: const {});
    ref.read(vcSpeakingProvider.notifier).reset();
    ref.read(vcLocalSpeakingProvider.notifier).reset();
    ref.read(vcLevelsProvider.notifier).reset();
    ref.read(vcLocalLevelProvider.notifier).reset();
    if (camera) _broadcastCameraState(false);
    if (sharing) _broadcastScreenState(false);
    _broadcastAudioState();
  }

  /// The room we sit in is no AFK room any more: people are heard again, and our mic
  /// waits for the person to open it.
  void _wakeRoom(String serverId, String channelId) {
    if (!state.isSilent || _leaving) return;
    final mic = keptMuted(_micModel);
    _mutedBeforeDeafen = mic.mutedBeforeDeafen;
    state = state.copyWith(
        isSilent: false, isMuted: mic.muted, isDeafened: mic.deafened);
    CallAudioHold.acquire('voice-channel');
    unawaited(_openMedia(serverId, channelId, ++_joinGen).catchError(
        (Object e) => debugPrint('[HOLLOW-VC] reopening the room failed: $e')));
  }

  /// Opens the mic as [state] has it and dials everyone in the room.
  Future<void> _openMedia(String serverId, String channelId, int gen) async {
    _setSpeakerRoute(state.isSpeakerOn);

    // CRITICAL: the service's localPeerId must be the ROUTABLE DEVICE id. VC
    // participants and signal senders are device-keyed, so a master id here
    // makes both sides elect themselves offerer: glare, crossed answers, dead mic.
    final localPeerId = await network_api.getLocalDevicePeerId() ??
        (ref.read(identityProvider).peerId ?? '');
    // Left or silenced meanwhile: the teardown has run and would never close this one.
    if (gen != _joinGen) return;
    final iceConfig = ref.read(iceConfigProvider);

    // Configure through the LOCAL handle, never `_service!`: a leave landing
    // between two of these awaits nulls the field, and the next `!` would throw.
    final svc = VoiceChannelService(
      localPeerId: localPeerId,
      iceServers: iceConfig,
    )
      // Each leg picks its own policy: relay-only for non-friends.
      ..iceConfigFor =
          (peerId) => ref.read(iceConfigProvider.notifier).forPeer(peerId);
    _service = svc;
    unawaited(svc.setAway(_phoneAway));
    final ownMaster = ref.read(identityProvider).peerId ?? '';
    svc.channelMembers = () {
      final sid = state.currentServerId, cid = state.currentChannelId;
      if (sid == null || cid == null) return const <String>{};
      return {
        for (final p in state.getParticipants(sid, cid))
          if (p != localPeerId && p != ownMaster) p,
      };
    };
    // A joiner's own node can turn gossip before this service exists.
    if (state.voiceMode == 'gossip') {
      svc.gossipNeighbors = state.gossipNeighbors;
      svc.gossipMode = true;
    }

    svc.preferredAudioInputDeviceId =
        await ref.read(audioInputDeviceProvider.future);
    svc.preferredAudioOutputDeviceId =
        await ref.read(audioOutputDeviceProvider.future);
    svc.preferredCameraDeviceId =
        await ref.read(cameraDeviceProvider.future);
    svc.cameraModeFor = () => loadCameraMode(ref);
    final blur = cameraBlurLines(ref);
    svc
      ..cameraBlurFor = blur.saved
      ..onCameraBlur = blur.live
      // Its next start, when the person is back, tells what is still wrong.
      ..onCameraBlurProblem = (problem) {
        if (!_cameraWaits) blur.problem(problem);
      }
      ..onCameraBlurWaived = blur.waived;

    final preset = await ref.read(audioQualityProvider.future);
    svc.opusBitrate = preset.bitrate;
    svc.opusStereo = preset.stereo;

    svc.voiceChain = await ref.read(voiceChainSettingsProvider.future);
    // Loading these hands the input threshold to the capture processor.
    await ref.read(inputThresholdEnabledProvider.future);
    await ref.read(inputThresholdDbProvider.future);

    // Bail before opening the mic if the channel is already behind us.
    if (await _joinSuperseded(gen, svc)) return;

    _armSframeKeylessWatchdog();

    // VAD writes go to vcSpeakingProvider, not VoiceChannelState, so a speaking
    // flip rebuilds only the glow consumers.
    svc.onSpeakingChanged = (speaking, localSpeaking) {
      ref.read(vcSpeakingProvider.notifier).set(speaking);
      ref.read(vcLocalSpeakingProvider.notifier).set(localSpeaking);
      // Sidechain: anyone talking pulls received share audio down.
      ShareAudioLevel.setSpeaking(speaking.isNotEmpty || localSpeaking);
    };
    // Levels ride their own providers: no speaking-cue widget rebuilds per tick.
    svc.pollInterval = ref.read(voicePollIntervalProvider);
    svc.onLevels = (remote, local) {
      ref.read(vcLevelsProvider.notifier).set(remote);
      ref.read(vcLocalLevelProvider.notifier).set(local);
    };

    // ICE repair, lever 1: the provider owns policy. Forced-relay users are
    // NEVER repaired, that routing is their deliberate choice.
    svc.isForcedRelay = () => ref.read(alwaysRelayCallsProvider);
    // A member on a bad connection is labelled on their own tile only.
    svc.onLinkHealth = (peerId, snapshot) =>
        ref.read(vcLinkHealthProvider.notifier).setFor(peerId, snapshot);
    svc.onLinkRoute = (peerId, route) =>
        ref.read(vcMediaRouteProvider.notifier).setFor(peerId, route);
    svc.onLinkDelay = (peerId, delay) =>
        ref.read(vcNetworkDelayProvider.notifier).setFor(peerId, delay);
    CaptureChainDelay.reset();
    svc.onLegGiveUp = (_) => _warnNoTurnOnce();
    // See the DM twin: an ICE restart offer needs the relay to carry it, so a
    // restart fired while our own relay link is down is a wasted attempt.
    svc.canSignal = () =>
        ref.read(connectionStatusProvider).relayStatus ==
        RelayConnectionStatus.connected;
    // Only the provider owns the participant sets, so it answers this.
    svc.isChannelParticipant = (peerId) {
      final sid = state.currentServerId;
      final cid = state.currentChannelId;
      if (sid == null || cid == null) return false;
      return state.getParticipants(sid, cid).contains(peerId);
    };
    // A repaired audio PC changes our route hint, which lets the sharer promote us.
    svc.onIceRouteRepaired = (peerId, direct) {
      if (!direct) return;
      if (state.watchingScreenShares.contains(peerId)) {
        _scheduleRouteReprobe(peerId, delay: const Duration(seconds: 1));
      }
    };

    svc.onPeerConnected = (peerId) {
      if (_leaving || _stoppingScreenShare) return;

      // Screen audio on Windows rides the WebRtcService data channel.
      if (Platform.isWindows) {
        final webrtc = ref.read(webRtcProvider.notifier).service;
        if (!webrtc.hasPeerChannel(peerId)) {
          network_api.logFromDart(message: '[HOLLOW-AU-SCREEN] Ensuring WebRtcService DC for $peerId');
          webrtc.connectToPeer(peerId);
        }
      }

      _audioConnectedPeers.add(peerId);

      // Our route hint was probed before this PC settled; re-probe once, an
      // upgrade to `direct` lets the sharer promote us off the relay path.
      if (state.watchingScreenShares.contains(peerId)) {
        _scheduleRouteReprobe(peerId);
      }

      // Opt-in watching (issue #38): only peers that asked via screen_watch get
      // our share, and forwarder-served viewers never get a direct PC here.
      if (state.isScreenSharing &&
          _screenCaptureStream != null &&
          _watchers.contains(peerId) &&
          _branchOf(peerId) == null &&
          !_fwdBranches.containsKey(peerId)) {
        if (!_outgoingScreenShares.containsKey(peerId) &&
            _outgoingScreenShares.length < maxScreenShareOutgoing) {
          debugPrint('[HOLLOW-VC] Watcher $peerId connected — sending screen share offer');
          unawaited(_sendScreenShareToPeer(peerId).catchError((_) {}));
        }
      }
    };

    _listenForShareAudio();

    // Seed the share-audio bus, carrying live deafen state into a rejoin.
    ShareAudioLevel.setDeafened(state.isDeafened);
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

    svc.onRemoteVideoChanged = (peerId, renderer) {
      if (renderer != null) {
        _remoteCameraRenderers[peerId] = renderer;
      } else {
        _remoteCameraRenderers.remove(peerId);
      }
      final cameras = Map.of(state.peerCameraOn);
      cameras[peerId] = renderer != null;
      if (renderer == null) cameras.remove(peerId);
      state = state.copyWith(peerCameraOn: cameras);
    };

    // Cryptor failure states drive recovery instead of playing garbage.
    svc.onSframeCryptorState = _onSframeCryptorState;
    svc.onVoiceKeyless = _onVoiceKeyless;
    // A camera the service could not seal toward someone is off, not in clear.
    svc.onCameraUnsealed = () {
      if (state.isCameraOn && !_leaving) {
        unawaited(_setCamera(false).catchError((_) {}));
      }
    };
    svc.onCameraLost = svc.onCameraUnsealed;
    // It reads as muted, so nobody talks into silence; an unmute tries again.
    svc.onMicUnsealed = () {
      if (identical(_service, svc) && !state.isMuted && !state.isDeafened) {
        _setMic(_micModel.tapMute());
      }
    };
    svc.onLocalCamera = (stream) {
      if (identical(_service, svc)) _localCameraRenderer?.srcObject = stream;
    };

    // Before a leg exists, so no voice plays into a deafen we arrived with.
    await svc.setDeafened(state.isDeafened);
    if (await _joinSuperseded(gen, svc)) return;
    // Before the mic opens: a muted join opens its track off and never
    // records while alone (the meter loopback runs only while unmuted).
    _applyTxGate();
    await svc.startAudio(serverId, channelId);

    // The mic is live: if the channel went away while it opened, give it back.
    if (await _joinSuperseded(gen, svc)) return;

    // In PTT mode the mic starts capture-muted while state.isMuted stays false:
    // peers see us unmuted and the key gates actual transmission.
    _applyTxGate();
    // Everyone takes a newcomer for unmuted until it says otherwise.
    if (state.isMuted || state.isDeafened) _broadcastAudioState();

    // Re-assert the speaker route: the platform audio bring-up lands after the
    // early _setSpeakerRoute and can clobber it back to the earpiece.
    _setSpeakerRoute(state.isSpeakerOn);
    Future.delayed(const Duration(milliseconds: 1200), () {
      if (!_leaving && state.isInVoiceChannel) {
        _setSpeakerRoute(state.isSpeakerOn);
      }
    });

    // Voice chain checks for the session's life once frames flow: log its
    // state (frames > 0 is the proof it ran) and fall back to WebRTC NS when
    // its noise suppression cannot run here, a late create failure or a
    // mid-session panic included.
    unawaited(VoiceChainWatch.run(
      judge: () async {
        await svc.reconcileVoiceChain().catchError((_) {});
        return svc.lastVoiceChainState;
      },
      keepGoing: () =>
          identical(_service, svc) &&
          !_leaving &&
          state.isInVoiceChannel &&
          !svc.voiceChainFallbackOn,
    ));

    // Registered ONCE: this join path re-runs per join and would stack duplicate
    // listeners (#176: nine joins applied every slider step nine times). Guard
    // on prev==next because AsyncNotifier fires on initial load.
    if (!_deviceListenersWired) {
      _deviceListenersWired = true;
      // Voice chain settings: a live native update; a noise suppression
      // flip re-captures the mesh mic, so this must not stack per join.
      ref.listen(voiceChainSettingsProvider, (prev, next) {
        final settings = next.valueOrNull;
        if (settings == null || prev?.valueOrNull == settings) return;
        final svc = _service;
        if (svc == null) return;
        final nsWasOn = svc.voiceChain.ns.on;
        unawaited(svc.updateVoiceChain(settings).catchError((_) {}));
        if (settings.ns.on && !nsWasOn) {
          unawaited(Future.delayed(const Duration(seconds: 4), () {
            return _service?.reconcileVoiceChain().catchError((_) {}) ??
                Future.value();
          }));
        }
      });
      ref.listen(audioInputDeviceProvider, (prev, next) {
        if (prev?.valueOrNull == next.valueOrNull) return;
        unawaited(_service
                ?.setAudioInputDevice(next.valueOrNull)
                .catchError((_) {}) ??
            Future.value());
      });
      ref.listen(cameraDeviceProvider, (prev, next) {
        if (prev?.valueOrNull == next.valueOrNull) return;
        unawaited(_applyCameraDevice(next.valueOrNull));
      });
      ref.listen(cameraModeProvider, (prev, next) {
        if (prev == next) return;
        unawaited(_service?.setCameraMode(next).catchError((_) {}) ??
            Future.value());
      });
      listenToCameraBlur(
          ref,
          (on, {required pressed}) =>
              _service?.setCameraBlur(on, pressed: pressed));
      ref.listen(audioOutputDeviceProvider, (prev, next) {
        if (prev?.valueOrNull == next.valueOrNull) return;
        unawaited(_service
                ?.setAudioOutputDevice(next.valueOrNull)
                .catchError((_) {}) ??
            Future.value());
      });
    }

    // A key not delivered yet is rotated in by its MlsEpochChanged.
    await _keyRoom();

    // Each dial is a full PC bring-up, so re-check between them rather than
    // build a mesh into a channel we've left. Self-skip covers BOTH id forms:
    // a master-form self entry surviving a device-only skip was the ghost bug.
    final localMaster = ref.read(identityProvider).peerId ?? '';
    final existing = state.getParticipants(serverId, channelId);
    for (final peerId in existing) {
      if (peerId == localPeerId || peerId == localMaster) continue;
      if (await _joinSuperseded(gen, svc)) return;
      await svc.onPeerJoinedMyChannel(peerId);
    }
  }

  /// Called when a remote peer joins our current voice channel.
  Future<void> onRemotePeerJoined(String peerId,
      {bool isNewArrival = true}) async {
    if (state.isSilent) {
      _sendAudioState(peerId);
      return;
    }
    if (_service == null || !state.isInVoiceChannel) return;
    // Deafened means silence, so channel chatter cues stay out; your own
    // toggles still click. [isNewArrival] false is a re-announce, not an arrival.
    if (isNewArrival && !state.isDeafened) {
      SoundService.instance.play(HollowSound.joinVoice, duringCall: true);
    }
    await _service!.onPeerJoinedMyChannel(peerId);

    // Tell a late joiner we're sharing (badge + Watch banner). The screen_offer
    // only follows their screen_watch and a connected audio PC.
    if (state.isScreenSharing && _screenCaptureStream != null) {
      final json = <String, dynamic>{'enabled': true};
      if (state.screenShareLabel != null) {
        json['quality'] = state.screenShareLabel;
      }
      network_api.voiceChannelSendSignal(
        serverId: state.currentServerId!,
        channelId: state.currentChannelId!,
        peerId: peerId,
        signalType: 'screen_state',
        payload: jsonEncode(json),
      );
    }

    if (state.isCameraOn) {
      network_api.voiceChannelSendSignal(
        serverId: state.currentServerId!,
        channelId: state.currentChannelId!,
        peerId: peerId,
        signalType: 'camera_state',
        payload: jsonEncode({'enabled': true}),
      );
    }

    // audio_state is otherwise only sent on toggle, so a late joiner would miss it.
    if (state.isMuted || state.isDeafened) _sendAudioState(peerId);
  }

  /// Called when a remote peer leaves a voice channel.
  ///
  /// [inOurChannel] is false when they left another channel of a server we can
  /// see: the teardown is a no-op, but the leave cue must not fire.
  Future<void> onRemotePeerLeft(String peerId,
      {bool inOurChannel = true}) async {
    if (_service == null) return;
    if (inOurChannel && state.isInVoiceChannel && !state.isDeafened) {
      SoundService.instance.play(HollowSound.leaveVoice, duringCall: true);
    }
    await _service!.onPeerLeftMyChannel(peerId);
    _watchers.remove(peerId);
    _syncWatchers();
    _watcherDisplays.remove(peerId);
    _audioConnectedPeers.remove(peerId);
    _sframeFailures.removeWhere((k, _) => k.startsWith('$peerId|'));
    _sframeHealProgress.remove(peerId);
    _sframeEscalations.remove(peerId);
    _sframeMissingKeyPings.remove(peerId);
    await _cleanupPeerScreenShare(peerId);
    await _cleanupPeerCamera(peerId);
  }

  /// Handle incoming WebRTC signal for voice channel.
  Future<void> handleSignal(
    String peerId,
    String signalType,
    String payload,
    String serverId,
    String channelId,
  ) async {
    if (signalType == 'audio_state') {
      _onRemoteAudioState(peerId, payload);
      return;
    }
    if (signalType == 'recording_start') {
      ref.read(recordingProvider.notifier).onRemoteRecordingStart(peerId);
      return;
    }
    if (signalType == 'recording_stop') {
      ref.read(recordingProvider.notifier).onRemoteRecordingStop(peerId);
      return;
    }
    // An app too old to know of the AFK room offers its media there: none is taken.
    if (state.isSilent) return;
    if (signalType == 'camera_state') {
      _handleCameraState(peerId, payload);
      return;
    }
    if (signalType == 'screen_offer') {
      await _handleScreenOffer(peerId, payload, serverId, channelId);
      return;
    }
    if (signalType == 'screen_answer') {
      await _handleScreenAnswer(peerId, payload);
      return;
    }
    if (signalType == 'screen_ice') {
      await _handleScreenIce(peerId, payload);
      return;
    }
    if (signalType == 'screen_state') {
      _handleScreenState(peerId, payload);
      return;
    }
    if (signalType == 'screen_watch') {
      await _handleScreenWatch(peerId, payload);
      return;
    }
    if (signalType == 'screen_assign') {
      await _handleScreenAssign(peerId, payload);
      return;
    }
    if (_service == null) return;
    await _service!.handleSignal(
        peerId, signalType, payload, serverId, channelId);
  }

  /// Leave the current voice channel.
  Future<void> leaveChannel() async {
    _seatWish++;
    // A seat still on its way would land after this leave and hold us there.
    if (_seatSettled != null) await _seatLanded();
    final late = _asked;
    if (late != null && !state.isInVoiceChannel) {
      // It still has not landed: the node hears of the leave right behind the join.
      _asked = null;
      _joinGen++;
      await network_api
          .voiceChannelLeave(serverId: late.serverId, channelId: late.channelId)
          .catchError((_) {});
    }
    _carried = null;
    _endSession();
    await _leaveRoom();
  }

  /// The leave itself, for good or on the way to another room.
  Future<void> _leaveRoom() {
    _noTurnWarned = false;
    final running = _leaveInFlight;
    if (running != null) return running;
    if (!state.isInVoiceChannel || _leaving) return Future.value();
    final run = _leaveInFlight = _runLeave();
    return run.whenComplete(() {
      if (identical(_leaveInFlight, run)) _leaveInFlight = null;
    });
  }

  Future<void> _runLeave() async {
    _leaving = true;
    _silenceTimer?.cancel();
    _silenceTimer = null;
    // Retire the join before the FFI round-trip, not after it.
    _joinGen++;

    final serverId = state.currentServerId!;
    final channelId = state.currentChannelId!;

    // Leave Rust FIRST, so a throwing cleanup can't leave us in the channel.
    try {
      await network_api.voiceChannelLeave(
        serverId: serverId,
        channelId: channelId,
      );
    } catch (e) {
      debugPrint('[HOLLOW-VC] voiceChannelLeave FFI error: $e');
    }

    await _teardownCall();

    _leaving = false;
  }

  /// Tear down all live call media, shared by `leaveChannel()` and the
  /// server-forced leave path in `onLocalLeft()`.
  ///
  /// One run at a time, every caller awaits it: Rust reports our own leave
  /// while `leaveChannel` is still tearing down, and two runs racing through
  /// the share maps can drop the mesh unclosed with its watchdogs still dialing.
  Future<void> _teardownCall() {
    final running = _teardownInFlight;
    if (running != null) return running;
    final done = Completer<void>();
    _teardownInFlight = done.future;
    unawaited(_runTeardown()
        .catchError((Object e) => debugPrint('[HOLLOW-VC] call teardown error: $e'))
        .whenComplete(() {
      if (identical(_teardownInFlight, done.future)) _teardownInFlight = null;
      // The mesh and its mic are closed: listening for the overlay may resume.
      overlayMic.release(OverlayMicHold.voiceChannel);
      done.complete();
    }));
    return done.future;
  }

  Future<void> _runTeardown() async {
    // Read before the first await: the left event clears the state while this
    // runs, and each watch still holds a forwarding offer to withdraw.
    final watched = Set.of(state.watchingScreenShares);
    _resetSframeHeal();
    // Whatever join is mid-flight no longer owns this call.
    _joinGen++;
    // Before any other await: no system audio leaves once the call ends.
    _screenShareAudio = false;
    await _teardownPhase('share audio capture', _stopShareAudio);
    await _teardownPhase('camera', _disposeCameraRenderers);
    _audioConnectedPeers.clear();
    await _teardownPhase(
        'screen shares', () => _cleanupAllScreenShares(watched));
    await _teardownPhase('share sound', _disposeShareSound);
    // AFTER the capturer is gone; idempotent with stopScreenShare.
    await _teardownPhase('voice redirect', _disarmVoiceRedirect);
    await _teardownPhase('share audio', _stopShareAudioPlayback);
    await _teardownPhase('mesh', () async {
      final mesh = _service;
      _service = null;
      await mesh?.closeAll();
    });
    ref.read(vcLinkHealthProvider.notifier).clear();
    ref.read(vcMediaRouteProvider.notifier).clear();
    ref.read(vcShareRouteProvider.notifier).clear();
    ref.read(vcNetworkDelayProvider.notifier).clear();
  }

  /// A phase that throws must not skip the ones after it: each owns peer
  /// connections, forwarder legs or watchdogs that would outlive the call.
  Future<void> _teardownPhase(
      String name, Future<void> Function() phase) async {
    try {
      await phase();
    } catch (e) {
      debugPrint('[HOLLOW-VC] call teardown ($name) failed: $e');
    }
  }

  Future<void> _disposeCameraRenderers() async {
    final local = _localCameraRenderer;
    _localCameraRenderer = null;
    if (local != null) {
      local.srcObject = null;
      await local.dispose();
    }
    final remote = List.of(_remoteCameraRenderers.values);
    _remoteCameraRenderers.clear();
    for (final renderer in remote) {
      renderer.srcObject = null;
      await renderer.dispose();
    }
  }

  Future<void> _stopShareAudioPlayback() async {
    final renderer = _screenAudioRenderer;
    _screenAudioRenderer = null;
    if (renderer != null) {
      ShareAudioLevel.detach(renderer);
      await renderer.stop();
    }
    ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.voiceChannel, false);
    final rx = _shareAudioRx;
    _shareAudioRx = null;
    try {
      ref
          .read(webRtcProvider.notifier)
          .service
          .releaseScreenAudioReceived(rx);
    } catch (_) {}
  }

  /// The room's receiver of peers' share audio, while it holds the shared
  /// `onScreenAudioReceived` slot (a DM call sets the same slot).
  void Function(String peerId, Uint8List data)? _shareAudioRx;

  @visibleForTesting
  void Function(String peerId, Uint8List data)? get debugShareAudioRx =>
      _shareAudioRx;

  @visibleForTesting
  void debugListenForShareAudio() => _listenForShareAudio();

  /// Incoming Opus share audio from peers. Windows plays it via an
  /// out-of-process exe; macOS/Linux not implemented (macOS uses Process Tap).
  void _listenForShareAudio() {
    final webrtc = ref.read(webRtcProvider.notifier).service;
    final rx = _shareAudioRx = (peerId, data) async {
      if (!acceptsShareAudioFrom(peerId)) return;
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

  /// Called after the local leave event arrives to update state.
  ///
  /// A non-null `_service` means Rust FORCED us out (lost visibility, demoted,
  /// kicked) and the call is still running, so the media teardown must run here.
  void onLocalLeft() {
    // The old room's end on the way to the next one, or the end of voice.
    final between = state.changingRoom && !_landing;
    final ownLeave = _leaving;
    _leaving = false;
    // A bring-up still walking its awaits would put this room back, or open a microphone
    // in none.
    _joinGen++;
    if (!between) {
      _landing = false;
      _carried = null;
      _settleSeat();
      // A forced leave never runs leaveChannel, which is the other end of a session.
      _endSession();
    }
    _silenceTimer?.cancel();
    _silenceTimer = null;
    if (state.isInVoiceChannel) {
      SoundService.instance.play(HollowSound.leaveVoice, duringCall: true);
    }
    if (_service != null) {
      // Our own leave is already tearing down and this joins it.
      if (!ownLeave) {
        debugPrint('[HOLLOW-VC] Forced leave — tearing down live call');
      }
      unawaited(_teardownCall());
    }
    if (!between) _resetSpeakerRoute();
    final carried = between ? _carried?.mic : null;
    state = state.copyWith(
        clearCurrent: true,
        changingRoom: between,
        isMuted: carried?.muted,
        isDeafened: carried?.deafened,
        isSpeakerOn: between ? state.isSpeakerOn : null);
    // Speaking state lives outside this state object — clear it with the rest.
    ref.read(vcSpeakingProvider.notifier).reset();
    ref.read(vcLocalSpeakingProvider.notifier).reset();
    ref.read(vcLevelsProvider.notifier).reset();
    ref.read(vcLocalLevelProvider.notifier).reset();
  }

  /// So the next call doesn't inherit a stale speakerphone state. A DM call taking over
  /// (accepted from inside the room) owns the route by now; a bare ring owns nothing, so
  /// the reset still runs under it. A next room sets its own route.
  void _resetSpeakerRoute() {
    if (!_isMobile || ref.read(callProvider.notifier).ownsRoute) return;
    unawaited(Helper.setSpeakerphoneOn(false).catchError((_) {}));
    ref.read(audioRouteProvider.notifier).reset();
  }

  // Push-to-talk transmit gate (issue #38). PTT state lives OUTSIDE
  // VoiceChannelState: a key press must not rebuild every watcher, and no
  // audio_state fans out per press, so peers see a PTT user as unmuted.
  bool _pttMode = false;
  bool _pttTransmit = false;

  /// The mic transmits only when EVERY gate is open: not muted or deafened,
  /// and in PTT mode the key held. A manual mute always wins over a held key.
  void _applyTxGate() {
    final gated =
        state.isMuted || state.isDeafened || (_pttMode && !_pttTransmit);
    if (_pttMode && state.isInVoiceChannel) {
      _vcLog('[HOLLOW-HOTKEY] VC tx gate: gated=$gated '
          '(muted=${state.isMuted} deafened=${state.isDeafened} '
          'held=$_pttTransmit service=${_service != null})');
    }
    _service?.setMuted(gated);
  }

  /// Hotkey layer: PTT key edge (true = held). Idempotent.
  void setPttTransmit(bool active) {
    if (_pttTransmit == active) return;
    _pttTransmit = active;
    if (state.isInVoiceChannel) {
      _vcLog('[HOLLOW-HOTKEY] VC PTT transmit=$active '
          '(mode=$_pttMode muted=${state.isMuted})');
    }
    _applyTxGate();
  }

  /// Hotkey layer: voice input mode changed (true = push-to-talk).
  void setVoiceInputMode(bool ptt) {
    if (_pttMode == ptt) return;
    _pttMode = ptt;
    _pttTransmit = false;
    _applyTxGate();
  }

  /// The mic before the current deafen ([MuteDeafen]); read only while deafened.
  bool _mutedBeforeDeafen = false;

  /// While deafened this unmutes AND undeafens (#154, [MuteDeafen]).
  void toggleMute() => _pressMic((mic) => mic.tapMute());

  /// Deafen silences the room and mutes our mic; undeafen gives back the mic
  /// from before the deafen ([MuteDeafen]).
  void toggleDeafen() => _pressMic((mic) => mic.tapDeafen());

  void _pressMic(MuteDeafen Function(MuteDeafen mic) press) {
    final carried = _carried;
    if (state.changingRoom && carried != null) {
      // Between two rooms the press is for the mic on its way.
      final next = press(carried.mic);
      _carried = carried.holding(next);
      _mutedBeforeDeafen = next.mutedBeforeDeafen;
      state = state.copyWith(isMuted: next.muted, isDeafened: next.deafened);
      // The old room may still be closing: it can only be shut, never opened.
      if (next.muted) _service?.setMuted(true);
      return;
    }
    if (_leaving || state.isSilent) return;
    _setMic(press(_micModel));
  }

  MuteDeafen get _micModel => MuteDeafen(
      muted: state.isMuted,
      deafened: state.isDeafened,
      mutedBeforeDeafen: _mutedBeforeDeafen);

  void _setMic(MuteDeafen next) {
    SoundService.instance.play(HollowSound.toggle, duringCall: true);
    final deafenChanged = next.deafened != state.isDeafened;
    _mutedBeforeDeafen = next.mutedBeforeDeafen;
    state = state.copyWith(isMuted: next.muted, isDeafened: next.deafened);
    _applyTxGate();
    if (deafenChanged) {
      // Fire-and-forget, so it carries its own catch: a sync try/catch around
      // an un-awaited future catches nothing and the rejection hits the zone
      // handler.
      unawaited(_service?.setDeafened(next.deafened).catchError((_) {}) ??
          Future.value());
      // setDeafened only zeroes WebRTC voice tracks; share audio has its own
      // player.
      ShareAudioLevel.setDeafened(next.deafened);
    }
    _broadcastAudioState();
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
  // attached is the HEADSET: iOS's port override outranks headphones and
  // drags capture to the built-in mic with it. See [AudioRoutes].
  Future<void> _applySpeakerRoute(bool speaker) async {
    await AudioRoutes.preferLoudRoute(speaker);
    try {
      await ref.read(audioRouteProvider.notifier).refresh();
    } catch (_) {
      // Provider torn down mid-join (leave raced the route apply).
    }
  }

  /// Toggle loudspeaker/earpiece while in a voice channel. Mobile only.
  void toggleSpeaker() => setSpeaker(!state.isSpeakerOn);

  /// Loudspeaker on or off, as the call notification's Speaker asks.
  void setSpeaker(bool on) {
    if (_leaving || !state.isInVoiceChannel) return;
    _setSpeakerRoute(on);
  }

  Future<void> selectAudioRoute(AudioRoute route) async {
    if (!_isMobile || _leaving || !state.isInVoiceChannel) return;
    // Keep isSpeakerOn meaning "hands-free" for proximity blanking and the row.
    state = state.copyWith(isSpeakerOn: route.kind != AudioRouteKind.earpiece);
    await ref.read(audioRouteProvider.notifier).select(route);
  }

  void setPeerVolume(String peerId, double volume) {
    final volumes = Map.of(state.peerVolumes);
    volumes[peerId] = volume;
    state = state.copyWith(peerVolumes: volumes);
    _service?.setRemoteVolume(peerId, volume);
  }

  /// Handle peer disconnect — remove from all voice channels.
  Future<void> onPeerDisconnected(String peerId) async {
    ref.read(recordingProvider.notifier).onPeerDisconnected(peerId);
    _audioConnectedPeers.remove(peerId);
    final updated = _deepCopyParticipants();
    for (final serverChannels in updated.values) {
      for (final channelPeers in serverChannels.values) {
        channelPeers.remove(peerId);
      }
      serverChannels.removeWhere((_, peers) => peers.isEmpty);
    }
    updated.removeWhere((_, channels) => channels.isEmpty);
    final audioStates = Map.of(state.peerAudioStates)..remove(peerId);
    state = state.copyWith(
        participants: updated, peerAudioStates: audioStates);

    // Awaited so the peer's PC + thread-set is gone before the next event.
    await _service?.closePeer(peerId);
    await _cleanupPeerScreenShare(peerId);
    await _cleanupPeerCamera(peerId);
  }

  void _broadcastAudioState() {
    if (!state.isInVoiceChannel) return;
    // The participant set is DEVICE-keyed (self included): skip both id forms.
    final localMaster = ref.read(identityProvider).peerId ?? '';
    final localDevice = _service?.localPeerId ?? _myDevicePeerId ?? '';
    final peers = state.getParticipants(
        state.currentServerId!, state.currentChannelId!);
    for (final peerId in peers) {
      if (peerId == localMaster || peerId == localDevice) continue;
      _sendAudioState(peerId);
    }
  }

  /// In the AFK room we are neither heard nor hear, whatever the mute waits to be.
  void _sendAudioState(String peerId) => network_api
      .voiceChannelSendSignal(
        serverId: state.currentServerId!,
        channelId: state.currentChannelId!,
        peerId: peerId,
        signalType: 'audio_state',
        payload: jsonEncode({
          'muted': state.isMuted || state.isSilent,
          'deafened': state.isDeafened || state.isSilent,
        }),
      )
      .catchError((_) {});

  void _onRemoteAudioState(String peerId, String payload) {
    try {
      final v = jsonDecode(payload);
      final muted = v['muted'] as bool? ?? false;
      final deafened = v['deafened'] as bool? ?? false;
      final audioStates = Map.of(state.peerAudioStates);
      audioStates[peerId] =
          PeerAudioState(isMuted: muted, isDeafened: deafened);
      state = state.copyWith(peerAudioStates: audioStates);
    } catch (_) {}
  }

  /// The other way than the camera is shown now.
  @visibleForTesting
  Future<void> toggleCamera() => setCamera(!state.isCameraOn);

  /// Turns the camera on or off. [withoutBlur] = the person's own press for no
  /// blur in this room.
  Future<void> setCamera(bool on, {bool withoutBlur = false}) async {
    if (_service == null || !state.isInVoiceChannel || _leaving) return;
    _cameraPressed = on;
    if (!on) _cameraWaitsIn = null;
    await _setCamera(on, withoutBlur: withoutBlur);
  }

  void _followPhone(bool away) {
    _phoneAway = away;
    unawaited((away ? _pauseCamera() : _resumeCamera()).catchError(
        (Object e) => _vcLog('[HOLLOW-VC] Camera with phone '
            '${away ? 'away' : 'back'}: $e')));
  }

  /// The others hear of it before the camera is closed: that waits for whatever
  /// holds the camera, and their picture of us would stand still. No press, so
  /// [_cameraPressed] stays.
  Future<void> _pauseCamera() async {
    final svc = _service;
    if (svc == null) return;
    if (cameraComing || state.isCameraOn) {
      _cameraWaitsIn = _cameraPressed == false ? null : svc;
    }
    final closing = svc.setAway(true);
    if (_cameraWaits && state.isCameraOn) {
      state = state.copyWith(isCameraOn: false);
      _broadcastCameraState(false);
      _reassertRouteSoon();
      await _dropSelfView();
    }
    await closing;
  }

  /// Turns on the camera that waits for the person, and says so when it stays
  /// off.
  Future<void> _resumeCamera() async {
    final svc = _service;
    if (svc == null) return;
    unawaited(svc.setAway(false));
    if (!_cameraWaits) return;
    _cameraWaitsIn = null;
    final news = ref.read(cameraBlurNewsProvider.notifier);
    final refused =
        await news.refusedDuring(() => _setCamera(true, byItself: true));
    if (!identical(_service, svc) ||
        _leaving ||
        state.isCameraOn ||
        cameraComing ||
        _cameraPressed == false) {
      return;
    }
    refused
        ? news.tell(CameraBlurProblem.notStarted)
        : ref.read(cameraStayedOffProvider.notifier).tell();
  }

  Future<void> _dropSelfView() async {
    // Taken first: a second "off", or the end of a camera that failed, runs
    // here at the same time.
    final renderer = _localCameraRenderer;
    _localCameraRenderer = null;
    if (renderer != null) {
      renderer.srcObject = null;
      await renderer.dispose();
    }
  }

  /// [byItself] = the camera of a person who is back: neither a sound nor
  /// another audio route.
  Future<void> _setCamera(bool on,
      {bool withoutBlur = false, bool byItself = false}) async {
    if (_service == null || !state.isInVoiceChannel || _leaving) return;
    final svc = _service!;

    if (on) {
      if (_phoneAway) {
        _cameraWaitsIn = svc;
        return;
      }
      _cameraStarts.add(svc);
      try {
        await _startCamera(svc, withoutBlur: withoutBlur, byItself: byItself);
      } finally {
        _cameraStarts.remove(svc);
      }
    } else {
      await svc.stopCamera();
      await _dropSelfView();
      if (!identical(_service, svc) || !state.isCameraOn) return;

      state = state.copyWith(isCameraOn: false);
      SoundService.instance.play(HollowSound.toggle, duringCall: true);
      _broadcastCameraState(false);
      _reassertRouteSoon();
    }
  }

  Future<void> _startCamera(VoiceChannelService svc,
      {required bool withoutBlur, required bool byItself}) async {
    final stream = await svc.startCamera(withoutBlur: withoutBlur);
    if (stream == null) return;

    final renderer = RTCVideoRenderer();
    await renderer.initialize();
    // Left or turned off meanwhile: whoever did it knows no renderer. Or a
    // second press for "on" was quicker.
    if (_leaving ||
        state.isCameraOn ||
        // [_pauseCamera] is behind this start and closes what it opened.
        _phoneAway ||
        _teardownInFlight != null ||
        !identical(_service, svc) ||
        !svc.isCameraOn) {
      await renderer.dispose();
      return;
    }
    // Not [stream]: a changed setting may have opened the camera again.
    _localCameraRenderer = renderer..srcObject = svc.localVideoStream;

    state = state.copyWith(
      isCameraOn: true,
      isFrontCamera: svc.useFrontCamera,
    );
    // After startCamera: a failed camera must not sound like it turned on.
    if (!byItself) {
      SoundService.instance.play(HollowSound.toggle, duringCall: true);
    }
    _broadcastCameraState(true);

    // Camera on implies hands-off use.
    if (!byItself && _isMobile && !state.isSpeakerOn) {
      _setSpeakerRoute(true);
    }
    _reassertRouteSoon();
  }

  /// Either camera flip restarts the platform audio unit (iOS VPIO especially),
  /// which can drop the active route, so re-assert once it settles.
  void _reassertRouteSoon() {
    if (!_isMobile) return;
    Future.delayed(const Duration(milliseconds: 1200), () {
      if (!_leaving && state.isInVoiceChannel) {
        _setSpeakerRoute(state.isSpeakerOn);
      }
    });
  }

  /// Switch between front and back camera (mobile).
  Future<void> switchCamera() async {
    if (_service == null || !state.isCameraOn || _leaving) return;
    final front = await _service!.switchCamera();
    state = state.copyWith(isFrontCamera: front);
  }

  void _broadcastCameraState(bool enabled) {
    if (!state.isInVoiceChannel) return;
    // Device-keyed set: skip both our id forms (see _broadcastAudioState).
    final localMaster = ref.read(identityProvider).peerId ?? '';
    final localDevice = _service?.localPeerId ?? _myDevicePeerId ?? '';
    final peers = state.getParticipants(
        state.currentServerId!, state.currentChannelId!);
    final payload = jsonEncode({'enabled': enabled});
    for (final peerId in peers) {
      if (peerId == localMaster || peerId == localDevice) continue;
      network_api.voiceChannelSendSignal(
        serverId: state.currentServerId!,
        channelId: state.currentChannelId!,
        peerId: peerId,
        signalType: 'camera_state',
        payload: payload,
      );
    }
  }

  Future<void> _cleanupPeerCamera(String peerId) async {
    final renderer = _remoteCameraRenderers.remove(peerId);
    if (renderer != null) {
      renderer.srcObject = null;
      await renderer.dispose();
    }
    if (state.peerCameraOn.containsKey(peerId)) {
      final cameras = Map.of(state.peerCameraOn)..remove(peerId);
      state = state.copyWith(peerCameraOn: cameras);
    }
  }

  void _handleCameraState(String peerId, String payload) {
    try {
      final v = jsonDecode(payload);
      final enabled = v['enabled'] as bool? ?? false;
      final cameras = Map.of(state.peerCameraOn);
      if (enabled) {
        cameras[peerId] = true;
      } else {
        cameras.remove(peerId);
        // Keep the renderer alive so the stream can resume when the camera comes
        // back: onTrack won't fire again for transceiver reuse. Disposed on leave.
      }
      state = state.copyWith(peerCameraOn: cameras);
    } catch (_) {}
  }

  /// Start sharing our screen to all peers in the current voice channel.
  Future<void> startScreenShare(
    String sourceId,
    int width,
    int height,
    int fps, {
    bool shareAudio = false,
    int pid = 0,
    int windowHwnd = 0,
    ScreenContentProfile profile = ScreenContentProfile.motion,
  }) async {
    if (!state.isInVoiceChannel || _leaving || state.isSilent) return;
    if (state.isScreenSharing || _shareStarting) return;

    final callState = ref.read(callProvider);
    if (callState.isScreenSharing) {
      debugPrint('[HOLLOW-VC] Cannot share screen — already sharing in DM call');
      return;
    }

    debugPrint('[HOLLOW-VC] Starting screen share: $sourceId ${width}x$height @${fps}fps');
    _screenShareMaxWidth = width;
    _screenShareMaxHeight = height;
    _screenShareFps = fps;
    _screenShareAudio = shareAudio;
    _screenSharePid = pid;
    _screenShareHwnd = windowHwnd;
    _screenShareProfile = profile;

    // Mint this share session's identity; a restart mints a new stream id.
    final rng = Random.secure();
    final session = _shareSessionId =
        List.generate(8, (_) => rng.nextInt(16).toRadixString(16)).join();
    final opened = await _openShare(session,
        sourceId: sourceId,
        width: width,
        height: height,
        fps: fps);
    if (opened == null) return;
    _shareOriginPeer = opened.origin;
    _screenCaptureStream = opened.capture;
    _localScreenPreviewRenderer = opened.preview;

    final qualityLabel = shareQualityLabel(width, height, fps);

    final localPeerId = ref.read(identityProvider).peerId ?? '';
    // Our own share takes focus only when nothing else holds it: focus moves
    // on a click, never on a new source.
    final keepFocus = state.focusedScreenSharePeerId != null;
    state = state.copyWith(
      isScreenSharing: true,
      screenShareLabel: qualityLabel,
      focusedScreenSharePeerId: keepFocus ? null : localPeerId,
      focusedSourceType: keepFocus ? null : 'screen',
    );
    SoundService.instance.play(HollowSound.joinStream, duringCall: true);

    // Freeze the mic servo so speaker bleed can't re-calibrate the trim.
    if (shareAudio) {
      ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.voiceChannel, true);
    }

    // ENTIRE-SCREEN anti-echo (Windows): a whole-system capture would re-capture
    // the peers' voices, so redirect all inbound audio to an out-of-process
    // renderer and exclude THAT pid. Armed once here, covering every peer.
    final isEntireScreen = pid == 0 && windowHwnd == 0;
    await _finishShareStart(
      session: session,
      shareAudio: shareAudio,
      armRedirect: debugArmEveryShare ||
          (Platform.isWindows && shareAudio && isEntireScreen),
    );
  }

  /// Set from the mint of a share session until its capture is ours or lost:
  /// the picker is up meanwhile, and a second start would race it.
  bool _shareStarting = false;

  /// True while [switchScreenShareSource] moves the share to a new capture.
  bool _shareSwitching = false;

  /// Moves our live share to another screen or window without ending it
  /// (#172). The session, its origin, every leg, sender and frame cryptor stay,
  /// so watchers keep watching with no new prompt; only the capture changes,
  /// and the share audio is captured again for the new source. A cancelled or
  /// failed capture leaves the share as it was. True once the share runs on
  /// the new source.
  Future<bool> switchScreenShareSource(
    String sourceId, {
    int pid = 0,
    int windowHwnd = 0,
  }) async {
    final session = _shareSessionId;
    if (session == null ||
        !state.isScreenSharing ||
        _shareSwitching ||
        _shareSuperseded(session)) {
      return false;
    }
    _shareSwitching = true;
    MediaStream? capture;
    try {
      capture = await ShareCapture.open(
          sourceId: sourceId,
          width: _screenShareMaxWidth,
          height: _screenShareMaxHeight,
          fps: _screenShareFps);
      if (_shareSuperseded(session)) return false;
      final old = _screenCaptureStream;
      // The fields move first: the track poller, any leg built from here on
      // and any audio capture started from here on read the new source.
      _screenCaptureStream = capture;
      _screenSharePid = pid;
      _screenShareHwnd = windowHwnd;
      final next = capture;
      capture = null;
      _localScreenPreviewRenderer?.srcObject = next;
      final direct = {..._outgoingScreenShares};
      final ingests = {
        for (final branch in _fwdBranches.values)
          if (branch.ingest != null) branch: branch.ingest!,
      };
      final rebuild = <String>[];
      final reingest = <_FwdBranch>[];
      // No viewer sees the new source with the old one's sound.
      if (_screenShareAudio) await _quietShareAudio();
      for (final e in direct.entries) {
        if (!await _moveLeg(e.value, next)) rebuild.add(e.key);
      }
      for (final e in ingests.entries) {
        if (!await _moveLeg(e.value, next)) reingest.add(e.key);
      }
      // A leg that cannot carry the new source (or its cap at the new size)
      // is offered again from it, never left on the capture about to stop.
      for (final viewer in rebuild) {
        if (_shareSuperseded(session) ||
            !identical(_outgoingScreenShares[viewer], direct[viewer])) {
          continue;
        }
        try {
          await _sendScreenShareToPeer(viewer);
        } catch (e) {
          _vcLog('[HOLLOW-VC] Share leg to $viewer not rebuilt: $e');
        }
      }
      for (final branch in reingest) {
        final svc = ingests[branch];
        if (_shareSuperseded(session) || !identical(branch.ingest, svc)) {
          continue;
        }
        branch.ingest = null;
        await _closeIngest(svc!, branch.forwarderId);
        await _ensureIngestLeg(branch);
      }
      if (_screenShareAudio && !_shareSuperseded(session)) {
        await _restartShareAudioFor(session);
      }
      await ShareCapture.close(old, null);
      _vcLog('[HOLLOW-VC] Share moved to a new source');
      return true;
    } catch (e) {
      _vcLog('[HOLLOW-VC] Share source switch failed, keeping the old one: $e');
      return false;
    } finally {
      _shareSwitching = false;
      await ShareCapture.close(capture, null);
    }
  }

  /// A phone's leg is encoded in software: the whole share goes to
  /// [PhoneShareRate.steady] until it ends, since every leg runs on the same
  /// CPU. Nothing raises it again, so it cannot flap.
  void _onShareEncodedInSoftware() {
    final session = _shareSessionId;
    // A share that is stopping must not be announced as live again.
    if (session == null ||
        _shareSuperseded(session) ||
        _screenShareFps <= PhoneShareRate.steady) {
      return;
    }
    // The field moves first: a leg not in the maps yet is built from it.
    final fps = _screenShareFps = PhoneShareRate.steady;
    _vcLog('[HOLLOW-VC] Software encoder: the share drops to $fps fps');
    for (final leg in [
      ..._outgoingScreenShares.values,
      for (final branch in _fwdBranches.values) ?branch.ingest,
    ]) {
      unawaited(leg.limitFps(fps).catchError((_) => false));
    }
    state = state.copyWith(
        screenShareLabel: shareQualityLabel(
            _screenShareMaxWidth, _screenShareMaxHeight, fps));
    _broadcastScreenState(true);
  }

  /// Moves one outgoing leg to [next]; false when it must be offered again.
  Future<bool> _moveLeg(ScreenShareService leg, MediaStream next) async {
    try {
      return await leg.replaceCaptureStream(next);
    } catch (e) {
      _vcLog('[HOLLOW-VC] A share leg could not take the new source: $e');
      return false;
    }
  }

  /// Whether the source we share is a whole screen whose capture would take
  /// this app's voices with it.
  bool get _shareWantsRedirect =>
      _screenSharePid == 0 &&
      _screenShareHwnd == 0 &&
      (debugArmEveryShare || Platform.isWindows);

  /// The share changed source: the old capture stops before the first await
  /// that could let a packet of it through, then the voice redirect goes when
  /// the new source needs none.
  Future<void> _quietShareAudio() async {
    await _stopShareAudio();
    if (!_shareWantsRedirect && _voiceRedirectActive) {
      await _disarmVoiceRedirect();
    }
  }

  /// One new capture for the new source, the voice redirect armed before it
  /// when it needs one.
  Future<void> _restartShareAudioFor(String session) async {
    // One a start of the old source landed since.
    if (_shareAudioCapture != null) await _quietShareAudio();
    if (_shareSuperseded(session)) return;
    if (_shareWantsRedirect && !_voiceRedirectActive) {
      await _armVoiceRedirect(session);
    }
    if (_shareSuperseded(session)) return;
    await _startShareSound(session);
    if (_shareSuperseded(session)) return;
    await _startShareAudio(session);
  }

  /// A stop, a leave, a kick or a newer start took [session] while it opened.
  bool _shareStartLost(String session) =>
      _shareSessionId != session || !state.isInVoiceChannel || _leaving;

  /// [_shareStartLost], or the share already ended after it went live.
  bool _shareSuperseded(String session) =>
      _shareStartLost(session) ||
      !state.isScreenSharing ||
      _stoppingScreenShare;

  /// Opens the capture and self-preview for [session]; null, with both
  /// closed, once the session was lost on the way. Nothing reaches the share
  /// fields before the last await, so no teardown can miss what this opened.
  Future<({MediaStream capture, RTCVideoRenderer preview, String origin})?>
      _openShare(
    String session, {
    required String sourceId,
    required int width,
    required int height,
    required int fps,
  }) async {
    _shareStarting = true;
    MediaStream? capture;
    RTCVideoRenderer? preview;
    var kept = false;
    try {
      final origin = await network_api.getLocalDevicePeerId() ??
          (ref.read(identityProvider).peerId ?? '');
      if (_shareStartLost(session)) return null;
      capture = await ShareCapture.open(
          sourceId: sourceId,
          width: width,
          height: height,
          fps: fps);
      if (_shareStartLost(session)) return null;
      preview = ShareCapture.newPreview();
      await preview.initialize();
      preview.srcObject = capture;
      if (_shareStartLost(session)) return null;
      kept = true;
      return (capture: capture, preview: preview, origin: origin);
    } catch (e) {
      _vcLog('[HOLLOW-VC] Share capture did not open ($sourceId): $e');
      rethrow;
    } finally {
      _shareStarting = false;
      if (!kept) {
        if (_shareSessionId == session) _shareSessionId = null;
        await ShareCapture.close(capture, preview);
      }
    }
  }

  Future<void> _finishShareStart({
    required String session,
    required bool shareAudio,
    required bool armRedirect,
  }) async {
    _screenShareExcludePid = 0;
    _voiceRedirectActive = false;
    // A stop, leave or newer start that landed during an await owns the
    // share now: announcing it would tell the room about a share nothing captures.
    if (armRedirect) {
      await _armVoiceRedirect(session);
      if (_shareSuperseded(session)) return;
    }

    // Opt-in watching (issue #38): no fan-out here. Peers learn from the
    // screen_state broadcast and request the share with screen_watch.

    // ONE audio capture per share, after the redirect armed (its excludePid).
    if (shareAudio) {
      await _startShareSound(session);
      if (_shareSuperseded(session)) return;
      await _startShareAudio(session);
      if (_shareSuperseded(session)) return;
    }

    _broadcastScreenState(true);

    _startScreenTrackPoller();
  }

  @visibleForTesting
  Future<void> debugFinishShareStart(
      {required bool armRedirect, bool shareAudio = false}) {
    _shareSessionId = 'debug-share';
    if (shareAudio) _screenShareAudio = true;
    return _finishShareStart(
        session: 'debug-share', shareAudio: shareAudio, armRedirect: armRedirect);
  }

  /// Starts the adopted share's audio capture as a live share start does.
  @visibleForTesting
  Future<void> debugStartShareAudio() => _startShareAudio(_shareSessionId!);

  /// Whether our share or the whole call is being taken down: no watch is
  /// served and no audio leaves meanwhile.
  bool get _shareEnding =>
      _stoppingScreenShare || _leaving || _teardownInFlight != null;

  /// The viewers our share's audio goes to over the data channel: every CURRENT
  /// watcher whose video we serve, on a direct leg that does not carry the sound
  /// itself or through a forwarder branch (a peer branch's own head included). A
  /// forwarder carries video only and, never a watcher, never hears it (#135).
  /// Read per packet, so an unwatch, leave or kick is silent at the next one.
  @visibleForTesting
  Set<String> get shareAudioTargets {
    if (!_screenShareAudio || _screenCaptureStream == null || _shareEnding) {
      return const {};
    }
    final served = <String>{
      for (final e in _outgoingScreenShares.entries)
        if (!e.value.carriesSound) e.key,
    };
    for (final branch in _fwdBranches.values) {
      served.addAll(branch.viewers);
      if (branch.isPeer) served.add(branch.forwarderId);
    }
    return served.intersection(_watchers);
  }

  /// Our share's sound track for [viewer]'s direct leg, or null: that viewer is
  /// served over the data channel. Never without a key to seal it.
  MediaStreamTrack? _soundFor(String viewer) {
    final sound = _shareSound;
    if (!_screenShareAudio || sound == null) return null;
    // Between two sources it is silent and comes back on the same track; one
    // that does not is given up, which offers the leg again without it.
    if (!sound.live && !_shareSwitching) return null;
    if (!(_watcherRoutes[viewer]?.audioTrack ?? false)) return null;
    if (!(_service?.frameCryptor?.isEnabled ?? false)) return null;
    return sound.track;
  }

  /// The start of a share's sound track running now: a new source waits for it
  /// ([_stopShareAudio]), or that start would capture the old one from then on.
  Future<void>? _shareSoundOpening;

  /// Puts [session]'s current source on its sound track, made on first use.
  Future<void> _startShareSound(String session) async {
    final before = _shareSoundOpening;
    final opening = () async {
      try {
        await before;
      } catch (_) {}
      if (!_shareSuperseded(session)) await _openShareSound(session);
    }();
    _shareSoundOpening = opening;
    try {
      await opening;
    } finally {
      if (identical(_shareSoundOpening, opening)) _shareSoundOpening = null;
    }
  }

  Future<void> _openShareSound(String session) async {
    if (!ShareSoundSupport.canSend || _shareSoundGivenUp == session) return;
    final capture = ShareSoundCapture(
        pid: _screenSharePid,
        windowHwnd: _screenShareHwnd,
        excludePid: _screenShareExcludePid);
    var sound = _shareSound;
    if (sound != null) {
      await sound.play(capture);
    } else {
      sound = await ShareSound.open(capture);
      if (sound == null) return;
      if (_shareSuperseded(session) || _shareSound != null) {
        await sound.dispose();
        return;
      }
      _shareSound = sound;
    }
    if (_shareSuperseded(session) || !identical(_shareSound, sound)) return;
    sound.onLost = () => _giveUpShareSound(session);
    if (!sound.live) _giveUpShareSound(session);
  }

  /// [session]'s sound track is silent for good. Each leg that carries it is
  /// offered again without, which is what tells its viewer to take the sound over
  /// the data channel.
  void _giveUpShareSound(String session) {
    final sound = _shareSound;
    if (sound == null || _shareSuperseded(session)) return;
    _shareSound = null;
    _shareSoundGivenUp = session;
    final silent = {
      for (final e in _outgoingScreenShares.entries)
        if (e.value.carriesSound) e.key: e.value,
    };
    _vcLog('[HOLLOW-AU-SCREEN] The share\'s sound track ended; '
        '${silent.length} viewer(s) go to the data channel');
    unawaited(() async {
      for (final e in silent.entries) {
        if (_shareSuperseded(session) ||
            !identical(_outgoingScreenShares[e.key], e.value)) {
          continue;
        }
        try {
          await _sendScreenShareToPeer(e.key);
        } catch (err) {
          _vcLog('[HOLLOW-VC] Share leg to ${e.key} not rebuilt: $err');
        }
      }
      await sound.dispose();
    }());
  }

  /// After every leg that carried it is closed.
  Future<void> _disposeShareSound() async {
    final sound = _shareSound;
    _shareSound = null;
    await sound?.dispose();
  }

  /// Starts [session]'s audio capture; one that lands after its share ended
  /// is stopped on the spot, never kept for a later share.
  Future<void> _startShareAudio(String session) async {
    final token = Object();
    _shareAudioToken = token;
    final capture = await _openShareAudio((packet) {
      if (!identical(_shareAudioToken, token)) return;
      _fanOutShareAudio(packet);
    });
    if (!identical(_shareAudioToken, token) || _shareSuperseded(session)) {
      if (identical(_shareAudioToken, token)) _shareAudioToken = null;
      await capture?.stop();
      return;
    }
    if (capture == null) {
      _vcLog('[HOLLOW-AU-SCREEN] share audio capture unavailable');
      _shareAudioToken = null;
      return;
    }
    _shareAudioCapture = capture;
    _armShareAudioWatchdog(session);
  }

  /// A capture whose process died while the share is live is started again,
  /// at most [_maxShareAudioRestarts] times, waiting longer each time.
  void _armShareAudioWatchdog(String session) {
    _shareAudioWatchdog?.cancel();
    final delay = Duration(seconds: 2 << _shareAudioRestarts);
    _shareAudioWatchdog = Timer(delay, () async {
      _shareAudioWatchdog = null;
      final capture = _shareAudioCapture;
      if (capture == null || _shareSuperseded(session)) return;
      if (capture.isActive) {
        _armShareAudioWatchdog(session);
        return;
      }
      if (_shareAudioRestarts >= _maxShareAudioRestarts) {
        _vcLog('[HOLLOW-AU-SCREEN] share audio capture died; out of restarts');
        return;
      }
      _shareAudioRestarts++;
      _vcLog('[HOLLOW-AU-SCREEN] share audio capture died; restart '
          '$_shareAudioRestarts/$_maxShareAudioRestarts');
      _shareAudioCapture = null;
      _shareAudioToken = null;
      try {
        await capture.stop();
      } catch (_) {}
      if (_shareSuperseded(session)) return;
      await _startShareAudio(session);
    });
  }

  /// Takes the capture away before the first await, so nothing that runs
  /// while it stops can send through it or restart it. The sound track goes
  /// silent with it and keeps its place on the legs.
  Future<void> _stopShareAudio() async {
    _shareAudioWatchdog?.cancel();
    _shareAudioWatchdog = null;
    _shareAudioToken = null;
    _shareAudioRestarts = 0;
    final capture = _shareAudioCapture;
    _shareAudioCapture = null;
    final silenced = _shareSound?.stop();
    try {
      await capture?.stop();
    } catch (e) {
      debugPrint('[HOLLOW-AU-SCREEN] share audio stop failed: $e');
    }
    await silenced;
    final opening = _shareSoundOpening;
    if (opening == null) return;
    // It ends by itself once the share did; a stop does not hang on it.
    try {
      await opening.timeout(const Duration(seconds: 2));
    } catch (_) {}
    await _shareSound?.stop();
  }

  Future<ShareAudioCapture?> _openShareAudio(
      void Function(Uint8List packet) onPacket) async {
    final starter = debugShareAudioStarter;
    if (starter != null) return starter(onPacket);
    try {
      if (Platform.isWindows || Platform.isLinux) {
        final capturer = ScreenAudioCapturer();
        final ok = await capturer.start(
          pid: _screenSharePid,
          windowHwnd: _screenShareHwnd,
          excludePid: _screenShareExcludePid,
          onPacket: onPacket,
        );
        return ok
            ? _ShareAudioAdapter(() => capturer.isActive, capturer.stop)
            : null;
      }
      if (Platform.isMacOS && MacOsScreenAudioSupport.hasSckAudio) {
        final capturer = MacSckScreenAudioCapturer();
        final ok = await capturer.start(onPacket: onPacket);
        return ok
            ? _ShareAudioAdapter(() => capturer.isActive, capturer.stop)
            : null;
      }
      if (Platform.isAndroid || Platform.isIOS) {
        final capturer = MobileScreenAudioCapturer();
        final ok = await capturer.start(onPacket: onPacket);
        return ok
            ? _ShareAudioAdapter(() => capturer.isActive, capturer.stop)
            : null;
      }
    } catch (e) {
      debugPrint('[HOLLOW-AU-SCREEN] share audio capture failed: $e');
    }
    return null;
  }

  void _fanOutShareAudio(Uint8List packet) {
    final targets = shareAudioTargets;
    if (targets.isEmpty) return;
    final webrtc = ref.read(webRtcProvider.notifier).service;
    for (final viewer in targets) {
      webrtc.sendScreenAudio(viewer, packet);
    }
  }

  bool _stoppingScreenShare = false;

  /// Stop sharing our screen.
  Future<void> stopScreenShare() async {
    if (_shareStarting && !state.isScreenSharing) {
      // The picker is still up: losing its session makes the start close
      // what it opens.
      _shareSessionId = null;
      return;
    }
    if (!state.isScreenSharing || _stoppingScreenShare) return;
    _stoppingScreenShare = true;
    debugPrint('[HOLLOW-VC] Stopping screen share');
    SoundService.instance.play(HollowSound.leaveStream, duringCall: true);
    ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.voiceChannel, false);

    try {
      _screenTrackPoller?.cancel();
      _screenTrackPoller = null;

      // Share audio first, taken before any await, then the outgoing PCs,
      // BEFORE disarming the redirect: otherwise the window where VC voices
      // play in-process is re-captured.
      _screenShareAudio = false;
      await _stopShareAudio();
      _watchers.clear();
      _syncWatchers();
      _watcherDisplays.clear();
      _watcherRoutes.clear();
      _viewerFwdFailures.clear();
      _viewerFwdRefusals.clear();
      // Unregister at every forwarder BEFORE the session ids clear, since the
      // unregister envelopes need the origin.
      await _teardownAllBranches(unregister: true, demote: false);
      _shareSessionId = null;
      _shareOriginPeer = null;
      // Taken out of the map before any await: a leg still being built
      // removes itself when its close lands, which would throw under a live
      // loop and skip the rest of the stop (#214).
      final sharePeers = _outgoingScreenShares.keys.toList();
      final legs = _outgoingScreenShares.values.toList();
      _outgoingScreenShares.clear();
      for (final service in legs) {
        try { await service.close(); } catch (_) {}
      }
      for (final peerId in sharePeers) {
        await _dropShareSenders(peerId);
      }
      await _disposeShareSound();

      await _disarmVoiceRedirect();

      if (_localScreenPreviewRenderer != null) {
        _localScreenPreviewRenderer!.srcObject = null;
        await _localScreenPreviewRenderer!.dispose();
        _localScreenPreviewRenderer = null;
      }

      // Both are async: an unawaited stop/dispose outlives the share.
      for (final t in _screenCaptureStream?.getTracks() ?? []) {
        try { await t.stop(); } catch (_) {}
      }
      await _screenCaptureStream?.dispose();
      _screenCaptureStream = null;

      _broadcastScreenState(false);

      final localPeerId = ref.read(identityProvider).peerId ?? '';
      String? newFocus = state.focusedScreenSharePeerId;
      bool clearFocus = false;
      if (newFocus == localPeerId) {
        // Only a share we're actually watching can take focus.
        final remoteSharerId = state.peerScreenSharing.entries
            .where((e) =>
                e.value && state.watchingScreenShares.contains(e.key))
            .map((e) => e.key)
            .firstOrNull;
        newFocus = remoteSharerId;
        clearFocus = remoteSharerId == null;
      }
      state = state.copyWith(
        isScreenSharing: false,
        clearScreenShareLabel: true,
        focusedScreenSharePeerId: clearFocus ? null : newFocus,
        clearFocusedSharer: clearFocus,
      );
      // A 0.15.0 sharer reads our share ending as us leaving and tears down
      // its leg to us: watch it again now, not once that leg times out.
      for (final origin in state.watchingScreenShares.toList()) {
        if (_shareMarks[origin] == false && _watchesDirect(origin)) {
          _rewatchShare(origin);
        }
      }
    } finally {
      _stoppingScreenShare = false;
    }
  }

  /// The redirect arm in flight; arms run one at a time, as native holds one
  /// redirect for the process.
  Future<void>? _armInFlight;

  /// Arms the entire-screen anti-echo voice redirect for [session]. An arm
  /// whose share ended meanwhile takes its own redirect back.
  Future<void> _armVoiceRedirect(String session) async {
    final previous = _armInFlight;
    final done = Completer<void>();
    _armInFlight = done.future;
    try {
      if (previous != null) await previous;
      if (_shareSuperseded(session)) return;
      try {
        _screenShareExcludePid = await _service?.startVoiceRedirect() ?? 0;
        _voiceRedirectActive = _screenShareExcludePid != 0;
        _vcLog('[HOLLOW-AU-SCREEN] VC voice redirect '
            '${_voiceRedirectActive ? "armed (pid=$_screenShareExcludePid)" : "not armed"}');
      } catch (e) {
        _vcLog('[HOLLOW-AU-SCREEN] VC voice redirect failed to arm: $e');
      }
      if (_voiceRedirectActive && _shareSuperseded(session)) {
        await _disarmVoiceRedirect();
      }
      await _redirectHeardSound(_incomingScreenShares.values.toList());
    } finally {
      if (identical(_armInFlight, done.future)) _armInFlight = null;
      done.complete();
    }
  }

  /// Test seam: stands in for the native redirect of a share's sound.
  @visibleForTesting
  Future<void> Function(
          List<({RTCRtpReceiver receiver, double volume})> heard)?
      debugRedirectSound;

  /// The sound of a share we watch joins the voices in the redirect's child:
  /// played in Hollow itself it would leave again inside our own entire-screen
  /// share.
  Future<void> _redirectHeardSound(List<ScreenShareService> legs) async {
    if (!_voiceRedirectActive) return;
    try {
      final heard = [for (final leg in legs) ...await leg.heardSound()];
      if (heard.isEmpty || !_voiceRedirectActive) return;
      await (debugRedirectSound ?? Helper.voiceRedirectStart)(heard);
    } catch (e) {
      _vcLog('[HOLLOW-AU-SCREEN] A watched share\'s sound was not redirected: $e');
    }
  }

  @visibleForTesting
  Future<void> debugArmVoiceRedirect() =>
      _armVoiceRedirect(_shareSessionId ??= 'debug-share');

  /// Disarm the entire-screen anti-echo voice redirect: restores in-process
  /// playout and shuts the renderer child down. No-op when not armed.
  Future<void> _disarmVoiceRedirect() async {
    _screenShareExcludePid = 0;
    if (!_voiceRedirectActive) return;
    _voiceRedirectActive = false;
    try {
      final service = _service;
      if (service != null) {
        await service.stopVoiceRedirect();
      } else {
        await Helper.voiceRedirectStop();
      }
      ShareAudioLevel.refreshLegs();
      _vcLog('[HOLLOW-AU-SCREEN] VC voice redirect disarmed');
    } catch (e) {
      _vcLog('[HOLLOW-AU-SCREEN] VC voice redirect disarm failed: $e');
    }
  }

  void setFocusedScreenShare(String peerId) {
    state = state.copyWith(focusedScreenSharePeerId: peerId);
  }

  /// Nothing focused: the stage shows everyone.
  void clearFocus() {
    if (state.focusedScreenSharePeerId == null) return;
    state = state.copyWith(clearFocusedSharer: true);
  }

  /// Set which source is focused (for mixed mode: screen share + cameras).
  void setFocusedSource(String peerId, String sourceType) {
    state = state.copyWith(
      focusedScreenSharePeerId: peerId,
      focusedSourceType: sourceType,
    );
  }

  /// Toggle the desktop tile-grid view of all sources (issue #38).
  void setGridView(bool on) {
    if (state.isGridView == on) return;
    state = state.copyWith(isGridView: on);
  }

  /// The ORIGINATOR of a screen signal: who the stream is FROM, vs [sender]
  /// who DELIVERED it. Equal on every direct leg; forwarder legs differ.
  String _origOf(String sender, Map<String, dynamic> v) {
    final origin = v['origin'];
    if (origin is Map) {
      final p = origin['peer'];
      if (p is String && p.isNotEmpty) return p;
    }
    return sender;
  }

  /// Our own share's `origin` sub-object for outgoing screen offers/ICE. Null
  /// until startScreenShare minted the session (absent origin = sender, so safe).
  Map<String, dynamic>? _myShareOrigin() {
    final stream = _shareSessionId;
    final peer = _shareOriginPeer;
    if (stream == null || peer == null || peer.isEmpty) return null;
    return {'peer': peer, 'kind': 'screen', 'stream': stream};
  }

  @visibleForTesting
  Future<void> debugSendScreenShareTo(String peerId) =>
      _sendScreenShareToPeer(peerId);

  /// Send our screen share to [peerId], creating its outgoing service.
  Future<void> _sendScreenShareToPeer(String peerId) async {
    final session = _shareSessionId;
    if (_legOutlived(session)) return;

    final iceConfig = ref.read(iceConfigProvider.notifier).forPeer(peerId);
    final localPeerId = ref.read(identityProvider).peerId ?? '';

    final service = debugDirectLegFactory?.call() ??
        ScreenShareService(
          localPeerId: localPeerId,
          iceServers: iceConfig,
        );

    service.onIceCandidate = (candidate) {
      if (!state.isInVoiceChannel) return;
      final origin = _myShareOrigin();
      network_api.voiceChannelSendSignal(
        serverId: state.currentServerId!,
        channelId: state.currentChannelId!,
        peerId: peerId,
        signalType: 'screen_ice',
        payload: jsonEncode({
          'candidate': candidate.candidate,
          'sdpMid': candidate.sdpMid,
          'sdpMLineIndex': candidate.sdpMLineIndex,
          'role': 'outgoing',
          'origin': ?origin,
        }),
      );
    };

    // Fast failover: without a disconnect handler a crashed viewer left the
    // encoder running and the slot occupied. Free it; the viewer re-watches.
    service.onDisconnected = () {
      if (_outgoingScreenShares[peerId] != service) return; // superseded
      _vcLog('[HOLLOW-VC] Direct share leg to $peerId died — releasing its '
          'slot (its re-watch will re-offer)');
      _outgoingScreenShares.remove(peerId);
      unawaited(service.close());
      unawaited(_dropShareSenders(peerId));
    };

    service.onSoftwareEncoder = (_) {
      if (identical(_outgoingScreenShares[peerId], service)) {
        _onShareEncodedInSoftware();
      }
    };

    // Close any prior outgoing service before overwriting the map entry, or
    // the old PC + thread-set is orphaned and can never be closed.
    final priorOutgoing = _outgoingScreenShares.remove(peerId);
    if (priorOutgoing != null) {
      await priorOutgoing.close();
      await _dropShareSenders(peerId);
    }
    // The share or call may have ended while the old leg closed: its teardown
    // already emptied the map, so a leg added now would never be closed.
    if (_legOutlived(session) || _outgoingScreenShares.containsKey(peerId)) {
      return;
    }
    _outgoingScreenShares[peerId] = service;

    try {
      // Clamp to what THIS viewer's display can show.
      final (effMaxW, effMaxH) = _effectiveCapFor(peerId);
      final offered = _screenCaptureStream!;
      final sdp = await service.createOfferFromStream(
        offered,
        maxWidth: effMaxW,
        maxHeight: effMaxH,
        fps: _screenShareFps,
        profile: _screenShareProfile,
        sound: _soundFor(peerId),
      );
      // The share changed source while this leg was built.
      final current = _screenCaptureStream;
      if (current != null && !identical(current, offered)) {
        await service.replaceCaptureStream(current);
      }

      bool ours() =>
          !_legOutlived(session) &&
          identical(_outgoingScreenShares[peerId], service);
      if (service.pc != null && _service?.frameCryptor != null) {
        if (!await _enableSframeOnScreenSharePc(
            service.pc!, _service!.frameCryptor!, peerId,
            isSender: true, ownsLeg: ours)) {
          if (!ours()) throw const ShareLegClosed();
          throw StateError('a share sender would leave unsealed');
        }
      }
      final sealed =
          _service?.frameCryptor?.sealedKinds('screen:$peerId') ?? const {};
      if (service.carriesSound && !sealed.contains(kShareSoundKind)) {
        throw StateError('the share\'s sound would leave unsealed');
      }

      final earlyKey = 'outgoing:$peerId';
      final early = _earlyScreenIce.remove(earlyKey);
      if (early != null && early.isNotEmpty) {
        debugPrint('[HOLLOW-VC] Flushing ${early.length} early screen ICE for outgoing:$peerId');
        for (final ice in early) {
          await service.handleIceCandidate(
            ice['candidate'] as String,
            ice['sdpMid'] as String?,
            ice['sdpMLineIndex'] as int?,
          );
        }
      }

      if (!state.isInVoiceChannel) return;
      // A stop or a newer leg closed this one while it was sealed.
      if (!ours()) throw const ShareLegClosed();

      final origin = _myShareOrigin();
      network_api.voiceChannelSendSignal(
        serverId: state.currentServerId!,
        channelId: state.currentChannelId!,
        peerId: peerId,
        signalType: 'screen_offer',
        payload: jsonEncode({
          // Only a viewer that asked for the track is told what is sealed.
          'sdp': service.carriesSound
              ? markShareSeals(sdp, sealed)
              : markShareSframe(sdp),
          'origin': ?origin,
        }),
      );

    } catch (e) {
      // A half-built service left in the map leaks its thread-set. Only this
      // call's own leg: a newer one may hold the slot by now.
      debugPrint('[HOLLOW-VC] _sendScreenShareToPeer($peerId) failed: $e');
      final ours = identical(_outgoingScreenShares[peerId], service);
      if (ours) _outgoingScreenShares.remove(peerId);
      await service.close();
      if (ours) await _dropShareSenders(peerId);
      if (e is ShareLegClosed) return;
      rethrow;
    }
  }

  /// Whether a leg built for [session] would outlive its share: the share
  /// stopped, changed, or the call is ending. A leg added after their
  /// teardown emptied the maps is never closed, and its peer connection keeps
  /// the capture running (#214).
  bool _legOutlived(String? session) =>
      session == null ||
      _shareSessionId != session ||
      _shareEnding ||
      _screenCaptureStream == null;

  /// Handle an incoming screen share offer. Uses the serverId/channelId from
  /// the dispatch, since the signal can arrive before onLocalJoined sets state.
  Future<void> _handleScreenOffer(
    String peerId,
    String payload,
    String serverId,
    String channelId,
  ) async {
    final v = jsonDecode(payload);
    final sdp = v['sdp'] as String? ?? '';
    if (sdp.isEmpty) return;

    // Everything about WHO the stream is from keys on the ORIGINATOR; [peerId]
    // (the deliverer) keeps transport routing. rawOrigin is echoed verbatim.
    final originPeer = _origOf(peerId, v);
    final rawOrigin =
        v['origin'] is Map ? Map<String, dynamic>.from(v['origin'] as Map) : null;

    debugPrint('[HOLLOW-VC] Received screen offer from $peerId (origin=$originPeer)');

    // Opt-in watching (issue #38): an offer we never asked for is dropped.
    // Consent refers to the ORIGINATOR's share, whoever delivers it.
    if (!state.watchingScreenShares.contains(originPeer)) {
      debugPrint('[HOLLOW-VC] Ignoring unsolicited screen offer for $originPeer (not watching)');
      return;
    }

    if (peerId == originPeer) _shareMarks[peerId] = sdpMarksShareSframe(sdp);

    // A direct offer supersedes any forwarder assignment for this origin.
    final staleAssignment = _screenAssignments.remove(originPeer);
    if (staleAssignment != null) {
      _maybeLeaveFwdRoom(staleAssignment.forwarder);
    }

    final answerSdp = await _attachIncomingShare(
      originPeer: originPeer,
      delivererPeer: peerId,
      rawOrigin: rawOrigin,
      offerSdp: sdp,
      viaForwarder: false,
      serverId: serverId,
      channelId: channelId,
    );
    if (answerSdp == null) return;

    network_api.voiceChannelSendSignal(
      serverId: serverId,
      channelId: channelId,
      peerId: peerId,
      signalType: 'screen_answer',
      payload: jsonEncode({
        'sdp': markShareSframe(answerSdp),
        'origin': ?rawOrigin,
      }),
    );
  }

  /// Shared construction of an incoming share leg: direct and forwarder-egress
  /// offers build the SAME service, keyed by ORIGINATOR everywhere (SFrame
  /// cryptor `'screen:$originPeer'`, renderer lookup), with the DELIVERER kept
  /// only for transport. Returns null when the incoming cap rejected the stream.
  ///
  /// Forwarder legs differ in two transport properties: STUN-only ICE (never
  /// forced-relay TURN, the forwarder IS the relay replacement) and COMPLETE
  /// SDPs, so no trickle lane and no early-ICE flush.
  Future<String?> _attachIncomingShare({
    required String originPeer,
    required String delivererPeer,
    required Map<String, dynamic>? rawOrigin,
    required String offerSdp,
    required bool viaForwarder,
    String? serverId,
    String? channelId,
  }) async {
    if (!_incomingScreenShares.containsKey(originPeer) &&
        _incomingScreenShares.length >= maxScreenShareIncoming) {
      debugPrint('[HOLLOW-VC] Rejecting screen offer for $originPeer — incoming cap ($maxScreenShareIncoming) reached');
      return null;
    }

    // Mark the originator as sharing (the offer can precede screen_state). No
    // auto-focus: watchScreenShare already focused it when the user opted in.
    final sharing = Map.of(state.peerScreenSharing);
    sharing[originPeer] = true;
    state = state.copyWith(peerScreenSharing: sharing);

    final iceConfig = viaForwarder
        ? _forwarderLegIceConfig()
        : ref.read(iceConfigProvider.notifier).forPeer(delivererPeer);
    final localPeerId = ref.read(identityProvider).peerId ?? '';

    // Drop the old cryptors too, so the new PC's receivers re-enable cleanly.
    ref.read(vcShareRouteProvider.notifier).setFor(originPeer, null);
    final priorIncoming = _incomingScreenShares.remove(originPeer);
    if (priorIncoming != null) {
      await priorIncoming.close();
      await _dropShareReceivers(originPeer);
    }

    final service = debugIncomingLegFactory?.call() ??
        ScreenShareService(
          localPeerId: localPeerId,
          iceServers: iceConfig,
          forwarderLeg: viaForwarder,
        );
    if (!viaForwarder) _incomingShareDeliverer[originPeer] = delivererPeer;

    service.preferredAudioOutputDeviceId =
        await ref.read(audioOutputDeviceProvider.future);

    service.onRoute = (pair) => _publishShareRoute(service, originPeer, pair,
        delivererPeer: delivererPeer, viaForwarder: viaForwarder);

    if (!viaForwarder) {
      service.onIceCandidate = (candidate) {
        network_api.voiceChannelSendSignal(
          serverId: serverId!,
          channelId: channelId!,
          peerId: delivererPeer,
          signalType: 'screen_ice',
          payload: jsonEncode({
            'candidate': candidate.candidate,
            'sdpMid': candidate.sdpMid,
            'sdpMLineIndex': candidate.sdpMLineIndex,
            'role': 'incoming',
            'origin': ?rawOrigin,
          }),
        );
      };
    }

    service.onRemoteTrackReady = () {
      debugPrint('[HOLLOW-VC] Screen share track ready from $originPeer');
      _watchConnectTimers.remove(originPeer)?.cancel();
      state = state.copyWith(
        focusedScreenSharePeerId:
            state.focusedScreenSharePeerId ?? originPeer,
      );
    };

    if (viaForwarder) {
      // Forwarder died mid-stream: the ladder re-requests the direct path. The
      // forwarder is an availability helper, never authority.
      service.onDisconnected = () {
        if (_incomingScreenShares[originPeer] != service) return;
        if ((_fwdFallbackCount[originPeer] ?? 0) >= 2) {
          // Only suspected dead, it may still take a fresh watch, but never
          // ends ours: one that truly is dead fails by itself soon after.
          if (service.failed || (_shareRewatches[originPeer] ?? 0) < 3) {
            _replaceFailedShareLeg(originPeer);
          }
          return;
        }
        _vcLog('[HOLLOW-VC] Forwarder leg for $originPeer disconnected — '
            'walking the fallback ladder');
        _fallbackToDirect(originPeer);
      };
    } else {
      // Fast failover on a dead direct leg (receiver-initiates, the lane's heal
      // doctrine), but only while the originator still advertises the share.
      service.onDisconnected = () {
        if (_incomingScreenShares[originPeer] != service) return;
        service.failed
            ? _replaceFailedShareLeg(originPeer)
            : _rerequestDirectShare(originPeer);
      };
    }

    // Connected, fed, and black (#202): ask for the share again. A forwarder
    // leg walks the ladder (the sharer skips that forwarder for us), and once
    // the ladder is spent, or on a direct leg, fresh legs at both ends.
    service.onBlind = (why) {
      if (_incomingScreenShares[originPeer] != service) return;
      _vcLog('[HOLLOW-VC] Share leg from $originPeer shows nothing ($why)');
      if (viaForwarder &&
          _screenAssignments.containsKey(originPeer) &&
          (_fwdFallbackCount[originPeer] ?? 0) < 2) {
        // The detach ends this leg at the forwarder: its death is not a
        // second failure. The sharer's next offer replaces it; until then
        // the no-show timer must not take this leg for the share.
        service.onDisconnected = null;
        _blindLegs[service] = true;
        _fallbackToDirect(originPeer);
      } else {
        _rewatchShare(originPeer);
      }
    };

    service.onSound =
        (_) => unawaited(_redirectHeardSound([service]));
    service.onSoundUnopened = () {
      if (_incomingScreenShares[originPeer] != service) return;
      _vcLog('[HOLLOW-VC] The sound of $originPeer\'s share has no decryptor');
      _dropShareTrack(originPeer);
    };

    _incomingScreenShares[originPeer] = service;
    _incomingShareOrigins[originPeer] = (
      deliverer: delivererPeer,
      kind: (rawOrigin?['kind'] as String?) ?? 'screen',
      stream: (rawOrigin?['stream'] as String?) ?? '',
    );

    final answerSdp = await service.handleOffer(offerSdp,
        sound: viaForwarder || delivererPeer != originPeer
            ? null
            : _hearingOf(originPeer, service, offerSdp));

    // Keyed on the ORIGINATOR, whose sender key encrypted the frames.
    if (service.pc != null && _service?.frameCryptor != null) {
      await _enableSframeOnScreenSharePc(
          service.pc!, _service!.frameCryptor!, originPeer, isSender: false);
    }

    if (!viaForwarder) {
      final earlyKey = 'incoming:$originPeer';
      final early = _earlyScreenIce.remove(earlyKey);
      if (early != null && early.isNotEmpty) {
        debugPrint('[HOLLOW-VC] Flushing ${early.length} early screen ICE for incoming:$originPeer');
        for (final ice in early) {
          await service.handleIceCandidate(
            ice['candidate'] as String,
            ice['sdpMid'] as String?,
            ice['sdpMLineIndex'] as int?,
          );
        }
      }
    }

    return answerSdp;
  }

  /// Lets [leg] open the section [offer] brings [originPeer]'s sound on: only a
  /// share we watch, whose sharer says it sealed the sound, with a key of ours to
  /// open it. Null = the leg takes no sound and the data channel brings it.
  ShareSoundHearing? _hearingOf(
      String originPeer, ScreenShareService leg, String offer) {
    if (!_takesShareTrack(originPeer) ||
        !(shareSdpSeals(offer)?.contains(kShareSoundKind) ?? false) ||
        !(_service?.frameCryptor?.isEnabled ?? false)) {
      return null;
    }
    return ShareSoundHearing(
        name: 'screen:$originPeer',
        cryptors: () => _service?.frameCryptor,
        watched: () =>
            identical(_incomingScreenShares[originPeer], leg) &&
            state.watchingScreenShares.contains(originPeer));
  }

  Future<void> _handleScreenAnswer(String peerId, String payload) async {
    final v = jsonDecode(payload);
    final sdp = v['sdp'] as String? ?? '';
    if (sdp.isEmpty) return;

    debugPrint('[HOLLOW-VC] Received screen answer from $peerId');
    final service = _outgoingScreenShares[peerId];
    if (service != null) {
      _shareMarks[peerId] = sdpMarksShareSframe(sdp);
      await service.handleAnswer(sdp);
    }
  }

  Future<void> _handleScreenIce(String peerId, String payload) async {
    final v = jsonDecode(payload);
    final candidate = v['candidate'] as String? ?? '';
    final sdpMid = v['sdpMid'] as String?;
    final sdpMLineIndex = v['sdpMLineIndex'] as int?;
    final role = v['role'] as String? ?? '';

    final ScreenShareService? service;
    final String queueKey;
    if (role == 'incoming') {
      // Sharer side: transport-keyed by the viewer the leg goes to.
      service = _outgoingScreenShares[peerId];
      queueKey = 'outgoing:$peerId';
    } else {
      // Viewer side: keyed by the stream's ORIGINATOR.
      final originPeer = _origOf(peerId, v);
      service = _incomingScreenShares[originPeer];
      queueKey = 'incoming:$originPeer';
    }
    if (service != null) {
      await service.handleIceCandidate(candidate, sdpMid, sdpMLineIndex);
    } else {
      _earlyScreenIce.putIfAbsent(queueKey, () => []).add({
        'candidate': candidate,
        'sdpMid': sdpMid,
        'sdpMLineIndex': sdpMLineIndex,
      });
    }
  }

  void _handleScreenState(String peerId, String payload) {
    final v = jsonDecode(payload);
    final enabled = v['enabled'] as bool? ?? false;
    final quality = v['quality'] as String?;

    debugPrint('[HOLLOW-VC] Screen state from $peerId: enabled=$enabled quality=$quality');

    final sharing = Map.of(state.peerScreenSharing);
    final labels = Map.of(state.peerScreenShareLabels);
    // Only on a real edge: a catch-up screen_state re-announces a live share.
    final wasSharing = sharing[peerId] ?? false;
    if (enabled != wasSharing && !state.isDeafened) {
      SoundService.instance.play(
        enabled ? HollowSound.joinStream : HollowSound.leaveStream,
        duringCall: true,
      );
    }
    if (enabled) {
      // Badge only — opt-in watching (issue #38) means a new share must
      // never steal focus or flip the view; the user presses Watch.
      sharing[peerId] = true;
      if (quality != null) labels[peerId] = quality;
    } else {
      sharing.remove(peerId);
      labels.remove(peerId);
      _watchConnectTimers.remove(peerId)?.cancel();
      final watching = state.watchingScreenShares.contains(peerId)
          ? ({...state.watchingScreenShares}..remove(peerId))
          : state.watchingScreenShares;
      unawaited(_endWatchOfShare(peerId));
      // If the leaving sharer was focused, switch to another WATCHED share.
      if (state.focusedScreenSharePeerId == peerId) {
        final nextFocus = _nextShareFocus(sharing, watching);
        state = state.copyWith(
          peerScreenSharing: sharing,
          peerScreenShareLabels: labels,
          watchingScreenShares: watching,
          focusedScreenSharePeerId: nextFocus,
          clearFocusedSharer: nextFocus == null,
        );
        return;
      }
      state = state.copyWith(
        peerScreenSharing: sharing,
        peerScreenShareLabels: labels,
        watchingScreenShares: watching,
      );
      return;
    }
    state = state.copyWith(
      peerScreenSharing: sharing,
      peerScreenShareLabels: labels,
    );
  }

  /// Sharer side of opt-in watching (issue #38): a peer asked to start or stop.
  Future<void> _handleScreenWatch(String peerId, String payload) async {
    final v = jsonDecode(payload);
    final want = v['want'] as bool? ?? false;
    final viewerW = (v['viewer_width'] as num?)?.toInt() ?? 0;
    final viewerH = (v['viewer_height'] as num?)?.toInt() ?? 0;
    final route = v['route'] as String? ?? '';
    final fwdCapable = v['fwd_capable'] as bool? ?? false;
    final relayPrivate = v['relay_private'] as bool? ?? false;
    final fwdSimulcast = v['fwd_simulcast'] as bool? ?? false;
    final refused = v['refused'] as String? ?? '';
    debugPrint('[HOLLOW-VC] Screen watch from $peerId: want=$want '
        'viewer=${viewerW}x$viewerH route=$route '
        'fwd_capable=$fwdCapable relay_private=$relayPrivate '
        'fwd_simulcast=$fwdSimulcast');

    if (want) {
      // Raced our stop or leave; the peer's badge clears via
      // screen_state{disabled}.
      if (!state.isScreenSharing || _screenCaptureStream == null) return;
      if (_shareEnding) return;
      _watchers.add(peerId);
      _syncWatchers();
      _watcherDisplays[peerId] =
          (w: viewerW, h: viewerH);
      _watcherRoutes[peerId] = (
        route: route,
        fwdCapable: fwdCapable,
        relayPrivate: relayPrivate,
        fwdSimulcast: fwdSimulcast,
        audioTrack: v['audio_track'] as bool? ?? false,
      );
      // A refusal takes the viewer off the refused branch first, so the
      // direct_failed path below records no failure for it.
      if (refused.isNotEmpty && !await _takeAssignRefusal(peerId, refused)) {
        return;
      }

      // A relay-routed step-3-capable viewer (non-empty route; old viewers must
      // never receive vc_screen_assign) is served THROUGH a forwarder: one
      // ingest copy, no per-viewer PC, no 15-cap slot.
      if (route == 'relay' || route == 'direct_failed') {
        // A branch HEAD reporting direct_failed is our own promoted forwarder
        // whose display failed: DEMOTE the branch, never re-ladder the head.
        if (route == 'direct_failed') {
          final headed = _fwdBranches[peerId];
          if (headed != null) {
            _vcLog('[HOLLOW-VC] Forwarder $peerId reported direct_failed — '
                'demoting its branch');
            await _revertBranchViewersToDirect(headed);
          }
        }
        final current = _branchOf(peerId);
        if (route == 'direct_failed' && current != null) {
          (_viewerFwdFailures[peerId] ??= <String>{})
              .add(current.forwarderId);
          await _removeViewerFromBranch(current, peerId);
        }
        if (route == 'relay') {
          // Re-sent watch (cap / Source change): the ingest is encoded at
          // max(effectiveViewerCap) over the branch audience. The
          // `_fwdBranches[peerId]` lookup is load-bearing: a branch HEAD is not
          // in its own `viewers` set, and without it a head's re-watch falls
          // through to a DIRECT offer that collides with the branch ingest's
          // sender cryptor on `screen:<head>` - black screen, then a heal storm.
          final branch = _fwdBranches[peerId] ?? current;
          if (branch != null) {
            await _reofferIngest(branch);
            return;
          }
        }
        final target = _pickForwarderFor(peerId);
        if (target != null) {
          await _assignViewerToForwarder(peerId, target);
          return;
        }
      }
      // A SPREAD direct viewer re-watching stays on its branch: refresh the
      // register's layer set and the ingest cap instead of bouncing it (a blink).
      if (route == 'direct') {
        final riding = _branchOf(peerId);
        if (riding != null &&
            _outgoingScreenShares.length >= maxDirectShareCopies) {
          await _reofferIngest(riding);
          return;
        }
      }
      // Viewer moved OFF the forwarder path (direct / exhausted ladder).
      final stale = _branchOf(peerId);
      if (stale != null) {
        await _removeViewerFromBranch(stale, peerId);
      }
      // Opportunistic rebalancer: relay-routed viewers that watched before any
      // direct fwd-capable watcher existed stayed on the VPS rung forever,
      // costing 2 uploads where a promotion costs 1. The promotion self-assign
      // also serves THIS watcher, so the direct path below must not run.
      if (await _maybeRebalanceOntoCandidate(peerId)) return;
      final existing = _outgoingScreenShares[peerId];
      if (existing != null) {
        // A re-sent watch is a cap change: try live setParameters first, and
        // renegotiate when the sender rejects it (brief stream restart).
        final (effW, effH) = _effectiveCapFor(peerId);
        final ok = await existing.updateResolutionCap(effW, effH);
        if (!ok) {
          debugPrint('[HOLLOW-VC] Live cap change rejected for $peerId — '
              're-offering share at ${effW}x$effH');
          await _sendScreenShareToPeer(peerId);
        }
        return;
      }
      // Upload spreading: a step-3-capable DIRECT viewer past the direct-copy
      // budget is served through a branch, which is what turns "one PC per
      // viewer" into "1-2 copies total" and makes the 15-cap dynamic.
      if (route == 'direct' &&
          _outgoingScreenShares.length >= maxDirectShareCopies) {
        final target = _pickSpreadTargetFor(peerId);
        if (target != null) {
          _vcLog('[HOLLOW-VC] Upload spreading: direct viewer $peerId → '
              '${target == peerId ? 'own branch (self-promotion)' : target} '
              '(${_outgoingScreenShares.length} direct cop'
              '${_outgoingScreenShares.length == 1 ? 'y' : 'ies'} running)');
          await _assignViewerToForwarder(peerId, target);
          return;
        }
      }
      if (_outgoingScreenShares.length >= maxScreenShareOutgoing) {
        debugPrint('[HOLLOW-VC] Watch request from $peerId ignored — outgoing cap ($maxScreenShareOutgoing) reached');
        return;
      }
      // Only offer once the audio PC is connected (Olm/MLS transport warm);
      // otherwise onPeerConnected sends it when the PC lands.
      if (_audioConnectedPeers.contains(peerId)) {
        await _sendScreenShareToPeer(peerId);
      }
    } else {
      _watchers.remove(peerId);
      _syncWatchers();
      _watcherDisplays.remove(peerId);
      _watcherRoutes.remove(peerId);
      final branch = _branchOf(peerId);
      if (branch != null) {
        await _removeViewerFromBranch(branch, peerId);
      }
      // A peer FORWARDER that stopped watching can't keep serving: no watch, no
      // consent. Its viewers revert to direct and re-ladder.
      final headed = _fwdBranches[peerId];
      if (headed != null) {
        _vcLog('[HOLLOW-VC] Peer forwarder $peerId stopped watching — '
            'reverting its branch');
        await _revertBranchViewersToDirect(headed);
      }
      final outgoing = _outgoingScreenShares.remove(peerId);
      if (outgoing != null) {
        await outgoing.close();
        await _dropShareSenders(peerId);
        debugPrint('[HOLLOW-VC] Stopped sending share to $peerId (viewer opted out)');
      }
      // A 0.15.0 viewer drops `screen:<us>` both ways as it unwatches, the
      // encryptor of ITS share to us included: watch that share again.
      if (_shareMarks[peerId] == false && _watchesDirect(peerId)) {
        _rewatchShare(peerId);
      }
    }
  }

  /// The resolution cap for [peerId]'s outgoing share PC: the share quality
  /// clamped to that viewer's reported display, unless they asked for source.
  ///
  /// [honorSource] false sizes by the DISPLAY alone. Used for SHARED ingest
  /// legs: a Source request is a favour to one consenting viewer and may never
  /// inflate a stream everyone else on that branch has to receive.
  (int, int) _effectiveCapFor(String peerId) {
    final d = _watcherDisplays[peerId];
    return ScreenShareService.effectiveViewerCap(
      _screenShareMaxWidth,
      _screenShareMaxHeight,
      d?.w ?? 0,
      d?.h ?? 0,
    );
  }

  /// ICE config for forwarder legs (ingest + egress attach): NO ice servers,
  /// host candidates only.
  ///
  /// DELIBERATELY not [iceConfigProvider]: "Always relay calls" forces a relay
  /// policy there and a forced-TURN leg would blackhole it - the forwarder IS
  /// the relay replacement.
  ///
  /// CRITICAL - the list must stay EMPTY. Configuring STUN servers BREAKS the
  /// leg: libwebrtc withholds its host candidates while it waits on them, so a
  /// host with IPv6-first DNS and no routable IPv6 path produced ZERO candidates.
  Map<String, dynamic> _forwarderLegIceConfig() => const {'iceServers': []};

  /// Our SDP for a leg to [forwarder]: the relay's own forwarder never learns
  /// our LAN (HOL-SEC-237); a member's engine may be on it with us, so a peer
  /// forwarder (a friend) gets every host candidate. The node strips again.
  String _sdpForForwarder(String forwarder, String sdp) =>
      ice_privacy.sdpForForwarder(sdp,
          forwarder: forwarder,
          infraForwarder: ref.read(forwarderInfoProvider).peerId);

  /// Whether a share may leave for a forwarder, or a forwarder's copy be shown:
  /// the forwarder ends DTLS, so only an SFrame layer keeps the share from it.
  static bool forwarderMayCarry(FrameCryptorService? sframe) =>
      sframe?.isEnabled ?? false;

  /// The viewer's `route` hint for screen_watch: one immediate stats pass.
  /// ADVISORY - a wrong hint is corrected by the ladder; "" keeps direct.
  Future<String> _routeHintTo(String peerId) async {
    // Already served through the forwarder: a re-watch (Source toggle) must not
    // bounce us to direct mid-stream. _fallbackToDirect bypasses this.
    if (_screenAssignments.containsKey(peerId)) return 'relay';
    // Keyless, a forwarder's copy would arrive in clear: ask for a direct leg.
    if (!forwarderMayCarry(_service?.frameCryptor)) return '';
    // Lab escape hatch: report "relay" WITHOUT the Always-relay privacy
    // semantics, which a LAN rig cannot otherwise simulate. Unset = inert.
    if (Platform.environment['HOLLOW_FORCE_RELAY_ROUTE'] == '1') {
      _vcLog('[HOLLOW-VC] route hint forced to relay (HOLLOW_FORCE_RELAY_ROUTE)');
      return 'relay';
    }
    // Forced-relay users are relay-routed by policy — no probe needed.
    if (ref.read(alwaysRelayCallsProvider)) return 'relay';
    try {
      final pc = _service?.pcFor(peerId);
      if (pc != null) {
        final route = await probeIceRouteOnce(pc);
        if (route != null) return route.isDirect ? 'direct' : 'relay';
      }
    } catch (_) {}
    return '';
  }

  /// The branch currently serving [viewerPeer], if any.
  _FwdBranch? _branchOf(String viewerPeer) {
    for (final b in _fwdBranches.values) {
      if (b.viewers.contains(viewerPeer)) return b;
    }
    return null;
  }

  /// Whether [forwarderPeer] may carry our share, for [viewer] when named. A
  /// forwarder leg has no ICE servers, so each one hands its far end the
  /// address of the near one (HOL-SEC-237): our leg to the forwarder must be
  /// one our policy connects directly, and [viewer] must not have refused it.
  /// We never learn who else a viewer keeps relayed: each end refuses on its
  /// own (the viewer's assign gate, the forwarder's node). The VPS forwarder
  /// is the relay's own box and is never judged here.
  bool _peerForwarderAllowed(String forwarderPeer, {String? viewer}) {
    if (ref.read(iceConfigProvider.notifier).relayOnlyWith(forwarderPeer)) {
      return false;
    }
    if (viewer == null || viewer == forwarderPeer) return true;
    return !(_viewerFwdRefusals[viewer]?.contains(forwarderPeer) ?? false);
  }

  /// Takes [viewer]'s refusal of the peer forwarder [forwarder]: it is never
  /// named to that viewer again this share. True when the viewer rode that
  /// branch and needs a new pick now; a refusal of an assignment we already
  /// replaced changes nothing else. Only a forwarder we could have named
  /// counts, so a viewer cannot grow the set past our watchers and branches.
  Future<bool> _takeAssignRefusal(String viewer, String forwarder) async {
    if (forwarder == viewer) return false;
    final named = _fwdBranches[forwarder];
    if (named == null ? !_watchers.contains(forwarder) : !named.isPeer) {
      return false;
    }
    (_viewerFwdRefusals[viewer] ??= <String>{}).add(forwarder);
    final current = _branchOf(viewer);
    if (current == null || current.forwarderId != forwarder) return false;
    _vcLog('[HOLLOW-VC] Viewer $viewer refused forwarder $forwarder — '
        'picking again');
    await _removeViewerFromBranch(current, viewer);
    return true;
  }

  @visibleForTesting
  Set<String> debugFwdRefusalsOf(String viewer) =>
      Set.unmodifiable(_viewerFwdRefusals[viewer] ?? const <String>{});

  /// Static selection for a relay-routed [viewer]: an existing peer branch with
  /// capacity, a promotable candidate, the VPS forwarder, or null (direct+TURN).
  /// Forwarders that already failed for this viewer are skipped, and after two
  /// failed rungs the viewer always goes direct.
  String? _pickForwarderFor(String viewer) {
    if (!forwarderMayCarry(_service?.frameCryptor)) return null;
    // No chains: a branch HEAD never rides ANOTHER forwarder.
    if (_fwdBranches.containsKey(viewer)) return null;
    final failed = _viewerFwdFailures[viewer] ?? const <String>{};
    if (failed.length >= 2) return null;
    // Privacy: a relay_private viewer (Always relay calls) must only touch
    // operator infrastructure — skip the peer rungs entirely.
    final privacyBound = _watcherRoutes[viewer]?.relayPrivate ?? false;
    if (!privacyBound) {
      // Fill existing peer branches before promoting new forwarders.
      for (final b in _fwdBranches.values) {
        if (!b.isPeer) continue;
        if (b.forwarderId == viewer || failed.contains(b.forwarderId)) {
          continue;
        }
        if (b.viewers.length >= maxPeerForwarderLegs) continue;
        if (!_peerForwarderAllowed(b.forwarderId, viewer: viewer)) continue;
        return b.forwarderId;
      }
      for (final entry in _watcherRoutes.entries) {
        final cand = entry.key;
        if (cand == viewer || failed.contains(cand)) continue;
        if (!entry.value.fwdCapable || entry.value.route != 'direct') continue;
        if (!_watchers.contains(cand)) continue;
        if (_fwdBranches.containsKey(cand)) continue;
        if (!_peerForwarderAllowed(cand, viewer: viewer)) continue;
        return cand;
      }
    }
    // The VPS infra forwarder is the reliability floor (and the ONLY
    // forwarder rung for privacy-bound viewers — same trust as TURN).
    final fwd = ref.read(forwarderInfoProvider);
    if (fwd.usable && !failed.contains(fwd.peerId)) return fwd.peerId;
    return null;
  }

  /// Upload spreading: pick a branch for a DIRECT viewer past the direct-copy
  /// budget. Differs from [_pickForwarderFor] in two deliberate ways:
  /// - Promotion prefers a watcher that already HOLDS a direct copy (it closes
  ///   on promotion), then the viewer ITSELF, then any other capable watcher.
  /// - With no peer forwarder to take the viewer, the VPS rung starts a branch
  ///   if none serves yet: past the direct-copy budget every further viewer
  ///   then costs the sharer no upload at all.
  String? _pickSpreadTargetFor(String viewer) {
    if (!forwarderMayCarry(_service?.frameCryptor)) return null;
    final failed = _viewerFwdFailures[viewer] ?? const <String>{};
    if (failed.length >= 2) return null;
    final privacyBound = _watcherRoutes[viewer]?.relayPrivate ?? false;
    if (!privacyBound) {
      for (final b in _fwdBranches.values) {
        if (!b.isPeer) continue;
        if (b.forwarderId == viewer || failed.contains(b.forwarderId)) {
          continue;
        }
        if (b.viewers.length >= maxPeerForwarderLegs) continue;
        if (!_peerForwarderAllowed(b.forwarderId, viewer: viewer)) continue;
        return b.forwarderId;
      }
      bool promotable(String cand) {
        final r = _watcherRoutes[cand];
        return r != null &&
            r.fwdCapable &&
            r.route == 'direct' &&
            _watchers.contains(cand) &&
            !_fwdBranches.containsKey(cand) &&
            _branchOf(cand) == null &&
            !failed.contains(cand) &&
            _peerForwarderAllowed(cand, viewer: viewer);
      }

      for (final cand in _outgoingScreenShares.keys) {
        if (cand != viewer && promotable(cand)) return cand;
      }
      if (promotable(viewer)) return viewer;
      for (final cand in _watcherRoutes.keys) {
        if (cand != viewer && promotable(cand)) return cand;
      }
    }
    final fwd = ref.read(forwarderInfoProvider);
    if (fwd.usable && !failed.contains(fwd.peerId)) return fwd.peerId;
    return null;
  }

  /// Opportunistic rebalancer: [candidate] just watched direct + `fwd_capable`
  /// while the VPS branch is serving, so promote it and migrate those viewers
  /// (relay media to 0, sharer upload 2 copies to 1), one blink each. Honors the
  /// same invariants as the pick: relay_private viewers never leave operator
  /// infrastructure, failed-forwarder memory is respected, the branch caps.
  Future<bool> _maybeRebalanceOntoCandidate(String candidate) async {
    if (!state.isScreenSharing || _screenCaptureStream == null) return false;
    if (!forwarderMayCarry(_service?.frameCryptor)) return false;
    final r = _watcherRoutes[candidate];
    if (r == null || !r.fwdCapable || r.route != 'direct' || r.relayPrivate) {
      return false;
    }
    if (!_peerForwarderAllowed(candidate)) return false;
    if (!_watchers.contains(candidate)) return false;
    // No chains: an existing head or branch rider is not a promotion target.
    if (_fwdBranches.containsKey(candidate)) return false;
    if (_branchOf(candidate) != null) return false;
    final vpsId = ref.read(forwarderInfoProvider).peerId;
    if (vpsId.isEmpty || vpsId == candidate) return false;
    final vps = _fwdBranches[vpsId];
    if (vps == null || vps.isPeer || vps.viewers.isEmpty) return false;
    final migrate = vps.viewers
        .where((viewer) =>
            _watchers.contains(viewer) &&
            !(_watcherRoutes[viewer]?.relayPrivate ?? false) &&
            _peerForwarderAllowed(candidate, viewer: viewer) &&
            !(_viewerFwdFailures[viewer]?.contains(candidate) ?? false))
        .take(maxPeerForwarderLegs)
        .toList();
    if (migrate.isEmpty) return false;
    _vcLog('[HOLLOW-VC] Opportunistic rebalance: promoting $candidate — '
        'migrating ${migrate.length}/${vps.viewers.length} viewer(s) off the '
        'VPS branch');
    final moved = <String>[];
    for (final viewer in migrate) {
      // MAKE-BEFORE-BREAK: assign to the peer branch and remove the viewer from
      // the VPS branch LOCALLY only. An eager `fwd_stream_auth` removal lets the
      // VPS kill the old egress before the assign lands, which reads as branch
      // failure and permanently marks the fresh candidate failed for that viewer.
      await _assignViewerToForwarder(viewer, candidate);
      // No branch, no supply there: whoever has not moved keeps the VPS copy.
      if (!_fwdBranches.containsKey(candidate)) break;
      vps.viewers.remove(viewer);
      moved.add(viewer);
    }
    await _dropLowRiders(vps, moved);
    if (vps.viewers.isEmpty) {
      vps.linger?.cancel();
      vps.linger = Timer(const Duration(seconds: 30), () {
        vps.linger = null;
        if (vps.viewers.isEmpty) {
          _teardownBranch(vps, unregister: true, demote: true);
        }
      });
    }
    return true;
  }

  /// Sharer side: serve [viewerPeer] through [forwarderPeerId] instead of a
  /// per-viewer PC. For a PEER forwarder, promotion also self-assigns it and
  /// closes our direct PC to it - ONE upload copy for the whole branch.
  Future<void> _assignViewerToForwarder(
      String viewerPeer, String forwarderPeerId) async {
    final origin = _myShareOrigin();
    if (origin == null) return;
    // Self-promotion: the viewer IS the branch, so it never goes into `viewers`
    // (that set is REMOTE legs) and gets its only assign below.
    final selfPromotion = viewerPeer == forwarderPeerId;
    var branch = _fwdBranches[forwarderPeerId];
    final isNewPeerBranch =
        branch == null && _watchers.contains(forwarderPeerId);
    final peerBranch = branch?.isPeer ?? isNewPeerBranch;
    if (peerBranch &&
        !_peerForwarderAllowed(forwarderPeerId, viewer: viewerPeer)) {
      _vcLog('[HOLLOW-VC] Not routing $viewerPeer through $forwarderPeerId: '
          'a leg on that path is relay-only');
      return;
    }
    if (branch == null) {
      branch = _FwdBranch(forwarderPeerId,
          isPeer: _watchers.contains(forwarderPeerId));
      // Decide simulcast AT CREATION so the first register already carries the
      // low_viewers set: the viewer's attach races the second register.
      branch.simulcast = !branch.isPeer ||
          (_watcherRoutes[forwarderPeerId]?.fwdSimulcast ?? false);
      _fwdBranches[forwarderPeerId] = branch;
      await network_api
          .joinForwarderRoom(forwarderPeerId: forwarderPeerId)
          .catchError((_) {});
      if (branch.isPeer) {
        _vcLog('[HOLLOW-VC] Promoted $forwarderPeerId to peer forwarder'
            '${branch.simulcast ? ' (simulcast)' : ''}');
      }
    }
    branch.linger?.cancel();
    branch.linger = null;
    if (!selfPromotion) {
      branch.viewers.add(viewerPeer);
    }
    // Register BEFORE any assignment leaves: both ride the SAME relay socket in
    // order, so the engine provably knows the stream before a promoted
    // forwarder's instant local self-attach can race it (unknown_stream).
    await _registerStreamAtForwarder(branch);
    await _ensureIngestLeg(branch);
    // Its ingest failed or it ended meanwhile: its viewers were handed back.
    if (!identical(_fwdBranches[forwarderPeerId], branch)) return;
    if (isNewPeerBranch) {
      // Self-assignment switches the forwarder's display onto its own engine,
      // so the close below lands on an already-superseded leg.
      if (state.isInVoiceChannel) {
        network_api
            .voiceChannelSendSignal(
              serverId: state.currentServerId!,
              channelId: state.currentChannelId!,
              peerId: forwarderPeerId,
              signalType: 'screen_assign',
              payload: jsonEncode(
                  {'origin': origin, 'forwarder': forwarderPeerId}),
            )
            .catchError((_) {});
      }
      final direct = _outgoingScreenShares.remove(forwarderPeerId);
      if (direct != null) {
        await direct.close();
        await _dropShareSenders(forwarderPeerId);
      }
    }
    if (selfPromotion) {
      // A second assign would make the viewer tear down and re-attach its leg.
      _vcLog('[HOLLOW-VC] Self-promoted $forwarderPeerId — its display '
          'rides its own branch (0 remote viewer(s) yet)');
      return;
    }
    if (!state.isInVoiceChannel) return;
    network_api
        .voiceChannelSendSignal(
          serverId: state.currentServerId!,
          channelId: state.currentChannelId!,
          peerId: viewerPeer,
          signalType: 'screen_assign',
          payload: jsonEncode({'origin': origin, 'forwarder': forwarderPeerId}),
        )
        .catchError((_) {});
    _vcLog('[HOLLOW-VC] Viewer $viewerPeer assigned to '
        '${branch.isPeer ? "peer" : "infra"} forwarder '
        '(${branch.viewers.length} viewer(s) on that branch)');
  }

  /// A branch's ingest cap: max(effectiveViewerCap) over ITS audience, remote
  /// viewers plus a peer branch's own display.
  ///
  /// Sized by DISPLAYS ONLY (`honorSource: false`): a branch ingest is SHARED,
  /// so honouring one viewer's Source request would inflate it on every other
  /// branch viewer's bandwidth. Source stays honoured on direct per-viewer PCs.
  (int, int) _ingestCap(_FwdBranch branch) {
    var w = 0, h = 0;
    final audience = <String>{
      ...branch.viewers,
      if (branch.isPeer) branch.forwarderId,
    };
    for (final viewer in audience) {
      final (vw, vh) = _effectiveCapFor(viewer);
      if (vw * vh >= w * h) {
        w = vw;
        h = vh;
      }
    }
    if (w == 0 || h == 0) return (_screenShareMaxWidth, _screenShareMaxHeight);
    return (w, h);
  }

  /// (Re-)register our stream + current allowlist at the branch's forwarder.
  /// Idempotent by contract, so every path about to offer an ingest calls it
  /// first: an ingest offer for a stream the forwarder doesn't know is refused
  /// with `unknown_stream`, and a registration can legitimately be missing.
  ///
  /// With a simulcast ingest the register also names the viewers to serve the
  /// LOW layer (rid q); layer choice applies at attach time.
  Future<void> _registerStreamAtForwarder(_FwdBranch branch) async {
    final origin = _myShareOrigin();
    if (origin == null) return;
    // q must already flow when the forwarder serves it to a low viewer, so it
    // settles FIRST. The forwarder takes a register's allowlist whole: one read
    // before an await would re-allow a viewer a `fwd_stream_auth` removed
    // meanwhile, so the payload is built after the last await.
    while (branch.simulcast) {
      final ingest = branch.ingest;
      final audience = _forwarderAudience(branch);
      branch.lowRiders.addAll(audience.where((v) => _wantsLowLayer(branch, v)));
      final want = branch.lowRiders.isNotEmpty;
      if (ingest == null || ingest.lowLayerSettled(want)) break;
      await ingest.setLowLayerWanted(want).catchError((_) {});
    }
    final audience = _forwarderAudience(branch);
    final low = branch.simulcast
        ? audience.where((v) => _wantsLowLayer(branch, v)).toList()
        : const <String>[];
    await network_api
        .forwarderSendSignal(
          forwarderPeerId: branch.forwarderId,
          signalType: 'fwd_stream_register',
          payload: jsonEncode({
            'origin': origin,
            'allowed_viewers': audience,
            if (branch.simulcast) 'low_viewers': low,
          }),
        )
        .catchError((_) {});
  }

  /// Everyone a branch's forwarder may serve: its viewers and a peer branch's
  /// own display. Never another forwarder: we supply each one ourselves, since
  /// a member feeding it for us could leave its viewers black (HOL-SEC-322).
  List<String> _forwarderAudience(_FwdBranch branch) => [
        ...branch.viewers,
        if (branch.isPeer) branch.forwarderId,
      ];

  /// Drops [gone] from the branch's low riders; q turns off with the last.
  Future<void> _dropLowRiders(_FwdBranch branch, Iterable<String> gone) async {
    var changed = false;
    for (final v in gone) {
      changed = branch.lowRiders.remove(v) || changed;
    }
    final ingest = branch.ingest;
    if (!changed || ingest == null || !branch.simulcast) return;
    await ingest
        .setLowLayerWanted(branch.lowRiders.isNotEmpty)
        .catchError((_) {});
  }

  /// Layer choice for one branch viewer: ride the LOW layer when it already
  /// covers their display. Source-quality viewers always ride the full layer.
  bool _wantsLowLayer(_FwdBranch branch, String viewerPeer) {
    final (fw, fh) = _ingestCap(branch);
    final (vw, vh) = _effectiveCapFor(viewerPeer);
    return ScreenShareService.viewerWantsLowLayer(fw, fh, vw, vh);
  }

  /// Create a branch's single ingest leg (no-op if live).
  Future<void> _ensureIngestLeg(_FwdBranch branch) async {
    if (branch.ingest != null) return;
    final session = _shareSessionId;
    if (_legOutlived(session)) return;
    if (!forwarderMayCarry(_service?.frameCryptor)) {
      _vcLog('[HOLLOW-VC] No ingest leg to ${branch.forwarderId}: '
          'the share has no SFrame key yet');
      return;
    }
    final origin = _myShareOrigin();
    if (origin == null) return;
    // Offer a 2-layer simulcast ingest only when the far engine can select
    // layers (the VPS always can; a peer forwarder only if its watch said so),
    // or an old engine would fan both layers interleaved = garbage.
    branch.simulcast = !branch.isPeer ||
        (_watcherRoutes[branch.forwarderId]?.fwdSimulcast ?? false);
    // Never offer an ingest for a stream the forwarder might not hold.
    await _registerStreamAtForwarder(branch);
    // A branch torn down meanwhile is never closed again (#214).
    if (_legOutlived(session) ||
        !identical(_fwdBranches[branch.forwarderId], branch) ||
        branch.ingest != null) {
      return;
    }
    final localPeerId = ref.read(identityProvider).peerId ?? '';
    final service = debugIngestLegFactory?.call() ??
        ScreenShareService(
          localPeerId: localPeerId,
          iceServers: _forwarderLegIceConfig(),
          forwarderLeg: true,
        );
    branch.ingest = service;
    // Not awaited: a close landing between here and the build would be missed by
    // the build's own close check. With no connection yet it only sets the flag.
    unawaited(service.setLowLayerWanted(branch.lowRiders.isNotEmpty));
    service.onSoftwareEncoder = (_) {
      if (identical(branch.ingest, service)) _onShareEncodedInSoftware();
    };
    // Forwarder dropped the ingest: revert this branch's audience to direct.
    service.onDisconnected = () {
      if (branch.ingest != service) return;
      _vcLog('[HOLLOW-VC] Ingest leg to ${branch.forwarderId} disconnected — '
          'reverting its viewers');
      _revertBranchViewersToDirect(branch);
    };
    try {
      final (capW, capH) = _ingestCap(branch);
      final offered = _screenCaptureStream!;
      await service.createOfferFromStream(
        offered,
        maxWidth: capW,
        maxHeight: capH,
        fps: _screenShareFps,
        profile: _screenShareProfile,
        simulcast: branch.simulcast,
      );
      final current = _screenCaptureStream;
      if (current != null && !identical(current, offered)) {
        await service.replaceCaptureStream(current);
      }
      bool ours() =>
          !_legOutlived(session) &&
          identical(_fwdBranches[branch.forwarderId], branch) &&
          identical(branch.ingest, service);
      // The forwarder ends DTLS: an unsealed ingest hands it the share.
      final pc = service.pc;
      if (pc != null) {
        final sframe = _service?.frameCryptor;
        if (sframe == null ||
            !await _enableSframeOnScreenSharePc(pc, sframe, branch.forwarderId,
                isSender: true,
                ingestName: _ingestName(service, branch.forwarderId),
                ownsLeg: ours)) {
          if (!ours()) throw const ShareLegClosed();
          throw StateError('the ingest sender would leave unsealed');
        }
      }
      // Forwarder legs ride COMPLETE SDPs (fwd_ice is reserved, unbuilt).
      final fullSdp = await service.gatheredLocalSdp();
      if (fullSdp == null || fullSdp.isEmpty) {
        throw Exception('ingest SDP gathering produced nothing');
      }
      // A stop or a teardown closed this leg while it was sealed.
      if (!ours()) throw const ShareLegClosed();
      branch.offered = service;
      await network_api.forwarderSendSignal(
        forwarderPeerId: branch.forwarderId,
        signalType: 'fwd_ingest_offer',
        payload: jsonEncode({
          'origin': origin,
          'sdp': _sdpForForwarder(branch.forwarderId, fullSdp),
        }),
      );
      _vcLog('[HOLLOW-VC] Ingest leg to ${branch.forwarderId} offered '
          '(${capW}x$capH)');
    } catch (e) {
      if (identical(branch.ingest, service)) branch.ingest = null;
      await _closeIngest(service, branch.forwarderId);
      if (e is ShareLegClosed) return;
      _vcLog('[HOLLOW-VC] Ingest leg setup failed: $e');
      // Nothing builds another one, and its viewers' legs to the forwarder
      // would stay up without a picture, which they cannot report.
      if (!_legOutlived(session) &&
          identical(_fwdBranches[branch.forwarderId], branch) &&
          branch.ingest == null) {
        await _revertBranchViewersToDirect(branch);
      }
    }
  }

  /// Re-offer a branch's ingest at the current cap: live setParameters first,
  /// renegotiate when the sender still rejects it.
  Future<void> _reofferIngest(_FwdBranch branch) async {
    // Attach-time only: live legs keep the layer they were given.
    await _registerStreamAtForwarder(branch);
    final svc = branch.ingest;
    if (svc != null) {
      final (capW, capH) = _ingestCap(branch);
      if (await svc.updateResolutionCap(capW, capH)) return;
      // Another re-offer replaced it meanwhile, or its branch ended.
      if (!identical(branch.ingest, svc)) return;
      _vcLog('[HOLLOW-VC] Live ingest cap change rejected — re-offering at '
          '${capW}x$capH');
      branch.ingest = null;
      await _closeIngest(svc, branch.forwarderId);
    }
    await _ensureIngestLeg(branch);
  }

  /// Remove a viewer from its branch; the LAST one starts the ~30 s linger.
  Future<void> _removeViewerFromBranch(
      _FwdBranch branch, String viewerPeer) async {
    if (!branch.viewers.remove(viewerPeer)) return;
    final origin = _myShareOrigin();
    if (origin == null) return;
    await network_api
        .forwarderSendSignal(
          forwarderPeerId: branch.forwarderId,
          signalType: 'fwd_stream_auth',
          payload: jsonEncode({
            'origin': origin,
            'add': const <String>[],
            'remove': [viewerPeer],
          }),
        )
        .catchError((_) {});
    await _dropLowRiders(branch, [viewerPeer]);
    if (branch.viewers.isEmpty) {
      branch.linger?.cancel();
      branch.linger = Timer(const Duration(seconds: 30), () {
        branch.linger = null;
        if (branch.viewers.isEmpty) {
          _teardownBranch(branch, unregister: true, demote: true);
        }
      });
    }
  }

  /// Tear down one branch: ingest leg + registration (when [unregister]),
  /// fwd-room release, and for an idle PEER branch with [demote] a revert to a
  /// direct per-viewer PC, since without viewers the engine detour buys nothing.
  Future<void> _teardownBranch(
    _FwdBranch branch, {
    required bool unregister,
    required bool demote,
  }) async {
    branch.linger?.cancel();
    branch.linger = null;
    _fwdBranches.remove(branch.forwarderId);
    final svc = branch.ingest;
    branch.ingest = null;
    if (svc != null) await _closeIngest(svc, branch.forwarderId);
    final origin = _myShareOrigin();
    // A viewer may land on this forwarder at any await here: the stream and
    // the head's display are then the new branch's, no longer ours to end.
    bool replaced() => _fwdBranches.containsKey(branch.forwarderId);
    if (unregister && origin != null && !replaced()) {
      await network_api
          .forwarderSendSignal(
            forwarderPeerId: branch.forwarderId,
            signalType: 'fwd_stream_unregister',
            payload: jsonEncode({'origin': origin}),
          )
          .catchError((_) {});
    }
    _maybeLeaveFwdRoom(branch.forwarderId);
    if (demote &&
        branch.isPeer &&
        !replaced() &&
        _watchers.contains(branch.forwarderId)) {
      if (state.isInVoiceChannel && origin != null) {
        network_api
            .voiceChannelSendSignal(
              serverId: state.currentServerId!,
              channelId: state.currentChannelId!,
              peerId: branch.forwarderId,
              signalType: 'screen_assign',
              payload: jsonEncode({'origin': origin, 'forwarder': ''}),
            )
            .catchError((_) {});
      }
      if (_audioConnectedPeers.contains(branch.forwarderId) &&
          !_outgoingScreenShares.containsKey(branch.forwarderId) &&
          _outgoingScreenShares.length < maxScreenShareOutgoing) {
        await _handBackDirect(branch.forwarderId);
      }
    }
  }

  /// Tear down every branch (share stop / channel leave).
  Future<void> _teardownAllBranches({
    required bool unregister,
    required bool demote,
  }) async {
    for (final branch in List.of(_fwdBranches.values)) {
      await _teardownBranch(branch, unregister: unregister, demote: demote);
    }
    // One replaced a moment ago may still send, and what follows a leave takes
    // every cryptor of the room.
    await Future.wait(_closingIngests.toList());
  }

  /// Leave a forwarder's relay room once neither side references it. NEVER for
  /// our OWN fwd room - the embedded engine's bridge owns that membership.
  void _maybeLeaveFwdRoom(String? forwarderPeerId) {
    if (forwarderPeerId == null || forwarderPeerId.isEmpty) return;
    if (forwarderPeerId == _myDevicePeerId) return;
    if (_fwdBranches.containsKey(forwarderPeerId)) return;
    if (_screenAssignments.values.any((a) => a.forwarder == forwarderPeerId)) {
      return;
    }
    network_api
        .leaveForwarderRoom(forwarderPeerId: forwarderPeerId)
        .catchError((_) {});
  }

  /// Shares whose sharer asked us to feed a forwarder, by originator: the
  /// stream we answered for, and whether its stop is still to come.
  final Map<String, ({String stream, bool stopDue})> _feedsDeclined = {};

  /// A sharer up to 0.15.2 may ask the viewer that forwards for it to feed its
  /// share into another forwarder too. We never do (HOL-SEC-322): the first
  /// ask for a share is answered "down", in that version's own form, so it
  /// goes on supplying that forwarder itself.
  ///
  /// True when this assign is only that ask, or the stop its sharer sends once
  /// answered: both name the forwarder we are on, and attaching to it again
  /// would break our own picture.
  bool _declineFeed(String originPeer, dynamic origin, String forwarder,
      String feedTarget) {
    final stream = origin is Map ? (origin['stream'] as String? ?? '') : '';
    final stays = forwarder == _screenAssignments[originPeer]?.forwarder;
    final declined = _feedsDeclined[originPeer];
    if (feedTarget.isEmpty) {
      if (declined == null || !declined.stopDue || declined.stream != stream) {
        return false;
      }
      _feedsDeclined[originPeer] = (stream: stream, stopDue: false);
      return stays;
    }
    _feedsDeclined[originPeer] = (stream: stream, stopDue: true);
    if (declined?.stream != stream) {
      _vcLog('[HOLLOW-VC] $originPeer asked us to feed $feedTarget — declined');
      network_api
          .voiceChannelSendSignal(
            serverId: state.currentServerId!,
            channelId: state.currentChannelId!,
            peerId: originPeer,
            signalType: 'screen_feed_state',
            payload: jsonEncode({
              'origin': {
                'peer': originPeer,
                'kind': origin is Map
                    ? (origin['kind'] as String? ?? 'screen')
                    : 'screen',
                'stream': stream,
              },
              'forwarder': feedTarget,
              'up': false,
            }),
          )
          .catchError((_) {});
    }
    return stays;
  }

  /// Viewer side of `vc_screen_assign`: the sharer routed us to a forwarder.
  /// Join its room and attach; the egress offer arrives as a ForwarderSignal.
  ///
  /// Trust model: the assignment is authenticated as coming from the STREAM'S
  /// ORIGINATOR (Rust's `inbound_origin_ok`) and only honored for a share we
  /// explicitly watch, so the sharer may name ANY forwarder for its own stream.
  Future<void> _handleScreenAssign(String peerId, String payload) async {
    final v = jsonDecode(payload);
    final origin = v['origin'];
    final originPeer = origin is Map ? (origin['peer'] as String? ?? '') : '';
    final forwarder = v['forwarder'] as String? ?? '';
    final feedTarget = v['feed_target'] as String? ?? '';
    // Rust already dropped spoofed origins (origin must name the SENDER);
    // consent still gates here — only honored for a share we're watching.
    if (originPeer.isEmpty || !state.watchingScreenShares.contains(originPeer)) {
      return;
    }

    if (_declineFeed(originPeer, origin, forwarder, feedTarget)) return;
    if (forwarder.isEmpty) {
      // Revert-to-direct: forget the assignment; the direct offer follows.
      final prev = _screenAssignments.remove(originPeer);
      _maybeLeaveFwdRoom(prev?.forwarder);
      // The promised direct offer can be withheld (the sharer gates on a warm
      // audio PC), so re-arm the timeout instead of stranding the tile.
      _armWatchNoShowTimer(originPeer);
      return;
    }
    if (!forwarderMayCarry(_service?.frameCryptor)) {
      _vcLog('[HOLLOW-VC] screen_assign names a forwarder while we hold no '
          'SFrame key — refusing, walking the ladder');
      _fallbackToDirect(originPeer);
      return;
    }
    // Privacy hard gate: a PEER forwarder leg has no ICE servers and hands
    // that member our address, so it is taken only from someone our policy
    // connects to directly (never under "Always relay calls", never from a
    // non-friend unless direct connections with them are on, HOL-SEC-237).
    // The operator-run infra forwarder is always acceptable; this catches a
    // buggy or malicious sharer.
    final advertised = ref.read(forwarderInfoProvider).peerId;
    final isInfra = advertised.isNotEmpty && forwarder == advertised;
    if (!isInfra &&
        ref.read(iceConfigProvider.notifier).relayOnlyWith(forwarder)) {
      _vcLog('[HOLLOW-VC] screen_assign names a peer forwarder our leg to it '
          'would keep relay-only — refusing it');
      _refuseAssignment(originPeer, forwarder);
      return;
    }
    _myDevicePeerId ??= await network_api.getLocalDevicePeerId();
    final isSelf = forwarder == _myDevicePeerId;
    _selfAttachRetried.remove(originPeer);
    final prevAssignment = _screenAssignments[originPeer];
    _screenAssignments[originPeer] = (
      forwarder: forwarder,
      kind: origin is Map ? (origin['kind'] as String? ?? 'screen') : 'screen',
      stream: origin is Map ? (origin['stream'] as String? ?? '') : '',
    );
    // Promotion replaces our existing direct leg: retire it OURSELVES, map-first
    // so its onDisconnected guard no-ops when the sharer's side closes.
    final prevService = _incomingScreenShares.remove(originPeer);
    ref.read(vcShareRouteProvider.notifier).setFor(originPeer, null);
    if (prevService != null) {
      await prevService.close();
      await _dropShareReceivers(originPeer);
    }
    if (!isSelf) {
      // Our OWN fwd room is joined by the embedded engine's bridge.
      await network_api
          .joinForwarderRoom(forwarderPeerId: forwarder)
          .catchError((_) {});
    }
    await network_api
        .forwarderSendSignal(
          forwarderPeerId: forwarder,
          signalType: 'fwd_attach',
          payload: jsonEncode({'origin': origin}),
        )
        .catchError((_) {});
    // Forwarder-to-forwarder reassignment: release the OLD forwarder's room once
    // nothing references it - a lingering membership blackholes targeted signals.
    if (prevAssignment != null && prevAssignment.forwarder != forwarder) {
      _maybeLeaveFwdRoom(prevAssignment.forwarder);
    }
    // The attach can die silently and our old delivery leg is already retired:
    // arm the no-show timer so dead air walks the ladder.
    _armWatchNoShowTimer(originPeer);
    _vcLog('[HOLLOW-VC] Assigned to ${isSelf ? "OUR OWN engine" : "forwarder"} '
        'for $originPeer — attaching');
  }

  /// Publishes the route of [leg], the share we watch from [originPeer]; null
  /// while it has none.
  void _publishShareRoute(
    ScreenShareService leg,
    String originPeer,
    IceRoute? pair, {
    required String delivererPeer,
    required bool viaForwarder,
  }) {
    if (_incomingScreenShares[originPeer] != leg) return;
    final vpsId = ref.read(forwarderInfoProvider).peerId;
    final ownDevice = _service?.localPeerId ?? _myDevicePeerId ?? '';
    ref.read(vcShareRouteProvider.notifier).setFor(
        originPeer,
        pair == null
            ? null
            : shareRouteOf(pair,
                viaForwarder: viaForwarder,
                byRelayForwarder: vpsId.isNotEmpty && vpsId == delivererPeer,
                byOwnApp: ownDevice.isNotEmpty && ownDevice == delivererPeer));
  }

  @visibleForTesting
  void debugShareLegRouted(String originPeer, IceRoute? pair,
          {required String delivererPeer, required bool viaForwarder}) =>
      _publishShareRoute(_incomingScreenShares[originPeer]!, originPeer, pair,
          delivererPeer: delivererPeer, viaForwarder: viaForwarder);

  /// Arm (or re-arm) the 20 s "nothing rendered" watchdog for a share we watch:
  /// a promised delivery can silently never arrive after our previous leg was
  /// retired. No-op when a renderer is already live; the fired timer re-checks.
  void _armWatchNoShowTimer(String originPeer) {
    if (!state.watchingScreenShares.contains(originPeer)) return;
    if (_showsShare(originPeer)) return;
    _watchConnectTimers.remove(originPeer)?.cancel();
    _watchConnectTimers[originPeer] = Timer(watchNoShow, () {
      _watchConnectTimers.remove(originPeer);
      if (!state.watchingScreenShares.contains(originPeer)) return;
      if (_showsShare(originPeer)) return;
      if ((_fwdFallbackCount[originPeer] ?? 0) < 2) {
        _fallbackToDirect(originPeer);
        return;
      }
      stopWatchingScreenShare(originPeer);
      _toast("Couldn't connect to the screen share", HollowToastType.error);
    });
  }

  /// Client-bound fwd_* signals. Gated hard: ingest answers only from OUR
  /// registered forwarder; egress offers only for origins we were assigned AND
  /// are watching, from that assignment's forwarder.
  Future<void> handleForwarderSignal(
      String fromPeer, String signalType, String payload) async {
    if (state.isSilent) return;
    Map<String, dynamic> v;
    try {
      v = Map<String, dynamic>.from(jsonDecode(payload) as Map);
    } catch (_) {
      return;
    }
    switch (signalType) {
      case 'fwd_ingest_answer':
        // Before its offer left, a leg is not sealed yet: an answer then would
        // connect it and send the forwarder the share in clear.
        final branch = _fwdBranches[fromPeer];
        final ingest = branch?.ingest;
        if (ingest == null || !identical(branch!.offered, ingest)) return;
        final sdp = v['sdp'] as String? ?? '';
        if (sdp.isEmpty) return;
        await ingest.handleAnswer(sdp);
      case 'fwd_egress_offer':
        await _handleFwdEgressOffer(fromPeer, v);
      case 'fwd_error':
        await _handleFwdError(fromPeer, v);
    }
  }

  /// The forwarder's egress offer for an assigned stream: same originator-keyed
  /// path as a direct offer, with the forwarder as DELIVERER. Replies a full SDP.
  Future<void> _handleFwdEgressOffer(
      String fromPeer, Map<String, dynamic> v) async {
    final origin = v['origin'];
    final originPeer = origin is Map ? (origin['peer'] as String? ?? '') : '';
    final sdp = v['sdp'] as String? ?? '';
    if (originPeer.isEmpty || sdp.isEmpty) return;
    final assignment = _screenAssignments[originPeer];
    if (assignment == null || assignment.forwarder != fromPeer) return;
    if (!state.watchingScreenShares.contains(originPeer)) return;
    if (!forwarderMayCarry(_service?.frameCryptor)) {
      _fallbackToDirect(originPeer);
      return;
    }
    final rawOrigin =
        origin is Map ? Map<String, dynamic>.from(origin) : null;
    final answer = await _attachIncomingShare(
      originPeer: originPeer,
      delivererPeer: fromPeer,
      rawOrigin: rawOrigin,
      offerSdp: sdp,
      viaForwarder: true,
    );
    if (answer == null) return;
    final fullAnswer =
        await _incomingScreenShares[originPeer]?.gatheredLocalSdp() ?? answer;
    await network_api
        .forwarderSendSignal(
          forwarderPeerId: fromPeer,
          signalType: 'fwd_egress_answer',
          payload: jsonEncode({
            'origin': rawOrigin,
            'sdp': _sdpForForwarder(fromPeer, fullAnswer),
          }),
        )
        .catchError((_) {});
  }

  /// FwdError: walk the fallback ladder; the forwarder is never authority.
  Future<void> _handleFwdError(String fromPeer, Map<String, dynamic> v) async {
    final origin = v['origin'];
    final originPeer = origin is Map ? (origin['peer'] as String? ?? '') : '';
    final code = v['code'] as String? ?? '';
    // Sharer side: our stream/ingest was refused by one of our branches.
    final branch = _fwdBranches[fromPeer];
    if (branch != null && originPeer == (_shareOriginPeer ?? '')) {
      _vcLog('[HOLLOW-VC] Forwarder ${branch.forwarderId} refused our stream '
          '($code) — reverting its viewers');
      await _revertBranchViewersToDirect(branch);
      return;
    }
    // Viewer side: a SELF-assigned display hitting unknown_stream is the local
    // attach racing our sharer's register - one bounded retry before laddering.
    final assignment = _screenAssignments[originPeer];
    if (assignment != null && assignment.forwarder == fromPeer) {
      if (code == 'unknown_stream' &&
          fromPeer == _myDevicePeerId &&
          _selfAttachRetried.add(originPeer)) {
        _vcLog('[HOLLOW-VC] Self-attach raced the register for $originPeer — '
            'retrying once');
        Timer(const Duration(milliseconds: 700), () {
          final a = _screenAssignments[originPeer];
          if (a == null || a.forwarder != fromPeer) return;
          if (!state.watchingScreenShares.contains(originPeer)) return;
          network_api
              .forwarderSendSignal(
                forwarderPeerId: fromPeer,
                signalType: 'fwd_attach',
                payload: jsonEncode({
                  'origin': {
                    'peer': originPeer,
                    'kind': a.kind,
                    'stream': a.stream,
                  },
                }),
              )
              .catchError((_) {});
        });
        return;
      }
      _fallbackToDirect(originPeer);
    }
  }

  /// Sharer-side fallback: [branch]'s forwarder refused or lost our ingest, so
  /// tear it down and serve its viewers direct PCs. The dead forwarder is
  /// remembered per viewer so a later re-watch never bounces them back onto it.
  Future<void> _revertBranchViewersToDirect(_FwdBranch branch) async {
    final origin = _myShareOrigin();
    final viewers = List.of(branch.viewers);
    // Before the first await: a re-watch during the close must not pick this
    // forwarder again.
    for (final viewer in viewers) {
      (_viewerFwdFailures[viewer] ??= <String>{}).add(branch.forwarderId);
    }
    await _teardownBranch(branch, unregister: false, demote: true);
    for (final viewer in viewers) {
      // Gone, or served by another branch since.
      if (!_watchers.contains(viewer) || _branchOf(viewer) != null) continue;
      if (state.isInVoiceChannel && origin != null) {
        network_api
            .voiceChannelSendSignal(
              serverId: state.currentServerId!,
              channelId: state.currentChannelId!,
              peerId: viewer,
              signalType: 'screen_assign',
              payload: jsonEncode({'origin': origin, 'forwarder': ''}),
            )
            .catchError((_) {});
      }
      if (_audioConnectedPeers.contains(viewer) &&
          !_outgoingScreenShares.containsKey(viewer) &&
          _outgoingScreenShares.length < maxScreenShareOutgoing) {
        await _handBackDirect(viewer);
      }
    }
  }

  /// Offers [viewer], off a branch that ended, a direct leg. A failure is
  /// logged, so it costs no other viewer of that branch its picture.
  Future<void> _handBackDirect(String viewer) async {
    try {
      await _sendScreenShareToPeer(viewer);
    } catch (e) {
      _vcLog('[HOLLOW-VC] Direct leg to $viewer not built: $e');
    }
  }

  /// Whether this client may serve as a viewer-peer forwarder: desktop only,
  /// gated on the "Peer media forwarding" toggle and NEVER under "Always relay
  /// calls". The engine's legs carry no ICE servers, so each leg is judged
  /// alone (HOL-SEC-237): we say no capability to a sharer we keep relay-only,
  /// and the node refuses a register or attach from such a peer.
  bool _canForwardShares() {
    if (kIsWeb) return false;
    if (!(Platform.isWindows || Platform.isLinux || Platform.isMacOS)) {
      return false;
    }
    if (ref.read(alwaysRelayCallsProvider)) return false;
    return ref.read(peerForwardingProvider);
  }

  /// Build a want=true screen_watch payload for [sharerPeer], shared by every
  /// send site so the capability flags can never drift. Advertising capability
  /// also arms the engine's expectation (we only forward streams we watch).
  Map<String, dynamic> _watchPayload(String sharerPeer,
      {required String route}) {
    final (viewerW, viewerH) = largestDisplayResolution();
    // Serving the sharer's ingest hands it our address: only when our leg to
    // it may be direct.
    final canFwd = _canForwardShares() &&
        !ref.read(iceConfigProvider.notifier).relayOnlyWith(sharerPeer);
    if (canFwd) {
      network_api
          .setForwarderExpectation(
              originPeer: sharerPeer, kind: 'screen', active: true)
          .catchError((_) {});
    }
    // Recorded here so every send site is covered without remembering to.
    _lastRouteHintSent[sharerPeer] = route;
    return {
      'want': true,
      'viewer_width': viewerW,
      'viewer_height': viewerH,
      'route': route,
      'fwd_capable': canFwd,
      // Privacy: forced-relay viewers only ever route through OPERATOR
      // infrastructure, so the sharer skips the peer rungs.
      'relay_private': ref.read(alwaysRelayCallsProvider),
      // Never the members our leg keeps relay-only (HOL-SEC-237): that list
      // would tell the sharer who we blocked and who is not our friend. We
      // refuse a forwarder we keep relayed when one is named.
      // The sharer offers a simulcast ingest only to forwarders that said so:
      // an old engine would interleave both layers down one egress stream.
      'fwd_simulcast': canFwd,
      // Never `fwd_feed`: a sharer up to 0.15.2 has whoever says it supply the
      // relay's forwarder in its place (HOL-SEC-322).
      // A hint of what this build can play; the leg we are offered is judged
      // on its own ([_hearingOf]).
      'audio_track': _takesShareTrack(sharerPeer),
    };
  }

  /// The last `route` hint we actually SENT per sharer: the baseline the
  /// re-probe compares against so a repeat watch only goes out on a real change.
  final Map<String, String> _lastRouteHintSent = {};

  /// Timers for the one-shot post-connect route re-probe, keyed by sharer.
  final Map<String, Timer> _routeReprobeTimers = {};

  /// A FRESH route probe for [peerId], bypassing [_routeHintTo]'s sticky
  /// "already assigned means relay" short-circuit: right for a re-watch, but a
  /// viewer parked on the VPS because the ICE race handed it a relay pair would
  /// report `relay` forever. The privacy/lab short-circuits stay - those are
  /// policy, not measurement.
  Future<String> _probeRouteFresh(String peerId) async {
    if (Platform.environment['HOLLOW_FORCE_RELAY_ROUTE'] == '1') return 'relay';
    if (ref.read(alwaysRelayCallsProvider)) return 'relay';
    try {
      final pc = _service?.pcFor(peerId);
      if (pc != null) {
        final route = await probeIceRouteOnce(pc);
        if (route != null) return route.isDirect ? 'direct' : 'relay';
      }
    } catch (_) {}
    return '';
  }

  /// Lever 2 of "direct whenever direct is possible": the watch `route` hint is
  /// probed ONCE, so a direct-capable viewer that lost the ICE nomination race
  /// would stay `route=relay` all session and never be promoted. Re-probe once
  /// the audio PC settled, and re-send the watch only if the verdict changed.
  void _scheduleRouteReprobe(String sharerPeer,
      {Duration delay = const Duration(seconds: 10)}) {
    if (!_canReprobeRoute(sharerPeer)) return;
    _routeReprobeTimers.remove(sharerPeer)?.cancel();
    _routeReprobeTimers[sharerPeer] = Timer(delay, () async {
      _routeReprobeTimers.remove(sharerPeer);
      if (!_canReprobeRoute(sharerPeer)) return;
      final fresh = await _probeRouteFresh(sharerPeer);
      if (fresh.isEmpty) return;
      final previous = _lastRouteHintSent[sharerPeer];
      if (fresh == previous) return;
      // Only an upgrade is worth acting on: a downgrade would bounce a working
      // path for no gain, and the ladder handles genuine failures.
      if (fresh != 'direct') return;
      if (!_canReprobeRoute(sharerPeer)) return;
      _vcLog('[HOLLOW-VC] Route re-probe for $sharerPeer: '
          '${previous ?? "?"} → direct — re-sending watch');
      network_api
          .voiceChannelSendSignal(
            serverId: state.currentServerId!,
            channelId: state.currentChannelId!,
            peerId: sharerPeer,
            signalType: 'screen_watch',
            payload: jsonEncode(_watchPayload(
              sharerPeer,
              route: fresh,
            )),
          )
          .catchError((_) {});
    });
  }

  /// Guard shared by the schedule and the fire: still in the VC, still watching
  /// this sharer, and not a forced-relay client (whose route is policy).
  bool _canReprobeRoute(String sharerPeer) =>
      state.isInVoiceChannel &&
      state.currentServerId != null &&
      state.currentChannelId != null &&
      state.watchingScreenShares.contains(sharerPeer) &&
      !ref.read(alwaysRelayCallsProvider);

  /// Viewer-side fallback: drop the assignment, detach, and re-watch with route
  /// "direct_failed" so the sharer descends its ladder. Two attempts per watch
  /// session; after that the 20 s watch timeout gives up with the toast.
  void _fallbackToDirect(String originPeer) {
    _dropAssignment(originPeer);
    if (!state.watchingScreenShares.contains(originPeer)) return;
    final attempts = _fwdFallbackCount[originPeer] ?? 0;
    if (attempts >= 2) return;
    _fwdFallbackCount[originPeer] = attempts + 1;
    if (!state.isInVoiceChannel) return;
    _vcLog('[HOLLOW-VC] Forwarder path failed for $originPeer — '
        're-watching (attempt ${attempts + 1})');
    network_api
        .voiceChannelSendSignal(
          serverId: state.currentServerId!,
          channelId: state.currentChannelId!,
          peerId: originPeer,
          signalType: 'screen_watch',
          payload: jsonEncode(_watchPayload(
            originPeer,
            route: 'direct_failed',
          )),
        )
        .catchError((_) {});
    // Fresh 20 s window for the direct offer to land.
    _watchConnectTimers.remove(originPeer)?.cancel();
    _watchConnectTimers[originPeer] = Timer(watchNoShow, () {
      _watchConnectTimers.remove(originPeer);
      if (!state.watchingScreenShares.contains(originPeer)) return;
      if (_showsShare(originPeer)) return;
      debugPrint('[HOLLOW-VC] Direct fallback for $originPeer timed out — reverting');
      stopWatchingScreenShare(originPeer);
      _toast("Couldn't connect to the screen share", HollowToastType.error);
    });
  }

  /// Tells [originPeer] at once that we will not take [forwarder] for its
  /// share, so it picks again (HOL-SEC-237). The watch names that forwarder and
  /// nothing else: never why, never who else we keep relayed. `route` stays
  /// "direct_failed" so an older sharer walks its ladder as before.
  void _refuseAssignment(String originPeer, String forwarder) {
    final answered = _assignRefusals[originPeer] ?? 0;
    if (answered >= maxAssignRefusals) {
      _fallbackToDirect(originPeer);
      return;
    }
    _dropAssignment(originPeer);
    if (!state.isInVoiceChannel) return;
    _assignRefusals[originPeer] = answered + 1;
    network_api
        .voiceChannelSendSignal(
          serverId: state.currentServerId!,
          channelId: state.currentChannelId!,
          peerId: originPeer,
          signalType: 'screen_watch',
          payload: jsonEncode({
            ..._watchPayload(originPeer, route: 'direct_failed'),
            'refused': forwarder,
          }),
        )
        .catchError((_) {});
    // A sharer that never picks again still meets the no-show ladder.
    _armWatchNoShowTimer(originPeer);
  }

  /// Forgets our forwarder assignment for [originPeer] and detaches from it.
  void _dropAssignment(String originPeer) {
    final prev = _screenAssignments.remove(originPeer);
    if (prev != null) {
      network_api
          .forwarderSendSignal(
            forwarderPeerId: prev.forwarder,
            signalType: 'fwd_detach',
            payload: jsonEncode({
              'origin': {
                'peer': originPeer,
                'kind': prev.kind,
                'stream': prev.stream,
              },
            }),
          )
          .catchError((_) {});
      _maybeLeaveFwdRoom(prev.forwarder);
    }
  }

  /// Re-requests per originator for a dead DIRECT incoming leg. Separate from
  /// [_fwdFallbackCount]: this path never claims a forwarder failed.
  final Map<String, int> _directRerequestCount = {};

  /// A direct incoming share leg looks dead while we still want the share. One
  /// that truly is fails by itself soon after, see [_replaceFailedShareLeg].
  ///
  /// Deliberately NOT [_fallbackToDirect]: that re-watches with
  /// `route: "direct_failed"`, telling the sharer to descend onto a forwarder,
  /// the wrong conclusion when nothing about the forwarder lane failed.
  void _rerequestDirectShare(String originPeer) {
    if (!state.watchingScreenShares.contains(originPeer)) return;
    // The originator stopped sharing: a clean end, not a failure.
    if (state.peerScreenSharing[originPeer] != true) return;
    if (!state.isInVoiceChannel) return;
    if (_screenAssignments.containsKey(originPeer)) return; // forwarder-served
    final attempts = _directRerequestCount[originPeer] ?? 0;
    if (attempts >= 2) return;
    _directRerequestCount[originPeer] = attempts + 1;
    _vcLog('[HOLLOW-VC] Direct share leg from $originPeer died — re-requesting '
        '(attempt ${attempts + 1}, receiver-initiates)');
    unawaited(() async {
      final route = await _routeHintTo(originPeer);
      if (!state.watchingScreenShares.contains(originPeer)) return;
      if (!state.isInVoiceChannel) return;
      network_api
          .voiceChannelSendSignal(
            serverId: state.currentServerId!,
            channelId: state.currentChannelId!,
            peerId: originPeer,
            signalType: 'screen_watch',
            payload: jsonEncode(_watchPayload(
              originPeer,
              route: route,
            )),
          )
          .catchError((_) {});
      _armWatchNoShowTimer(originPeer);
    }());
  }

  /// Viewer side of opt-in watching (issue #38): request [peerId]'s share.
  Future<void> watchScreenShare(String peerId) async {
    if (!state.isInVoiceChannel) return;
    if (state.peerScreenSharing[peerId] != true) return;
    if (state.watchingScreenShares.contains(peerId)) return;
    if (_incomingScreenShares.length >= maxScreenShareIncoming) {
      _toast('Watch limit reached ($maxScreenShareIncoming shares)',
          HollowToastType.error);
      return;
    }

    state = state.copyWith(
      watchingScreenShares: {...state.watchingScreenShares, peerId},
      focusedScreenSharePeerId: peerId,
      focusedSourceType: 'screen',
    );

    // Ship our display resolution so the sharer clamps our stream to what we
    // can show, plus our route hint and forwarding capability.
    final route = await _routeHintTo(peerId);
    network_api
        .voiceChannelSendSignal(
          serverId: state.currentServerId!,
          channelId: state.currentChannelId!,
          peerId: peerId,
          signalType: 'screen_watch',
          payload: jsonEncode(_watchPayload(
            peerId,
            route: route,
          )),
        )
        .catchError((_) {});

    // TURN often wins the nomination race by a single RTT on a path where
    // direct works, so take one more look once the audio PC settled.
    _scheduleRouteReprobe(peerId);

    // If no offer produces a live track in time, revert so the tile doesn't
    // spin forever. A dead forwarder assignment walks the ladder first.
    _watchConnectTimers.remove(peerId)?.cancel();
    _watchConnectTimers[peerId] = Timer(watchNoShow, () {
      _watchConnectTimers.remove(peerId);
      if (!state.watchingScreenShares.contains(peerId)) return;
      if (_showsShare(peerId)) return;
      if (_screenAssignments.containsKey(peerId) &&
          (_fwdFallbackCount[peerId] ?? 0) < 2) {
        _fallbackToDirect(peerId);
        return;
      }
      debugPrint('[HOLLOW-VC] Watch of $peerId timed out — reverting');
      stopWatchingScreenShare(peerId);
      _toast("Couldn't connect to the screen share", HollowToastType.error);
    });
  }

  /// Viewer side of opt-in watching (issue #38): stop receiving [peerId]'s
  /// share (the badge stays — the peer is still sharing to others).
  Future<void> stopWatchingScreenShare(String peerId) async {
    if (!state.watchingScreenShares.contains(peerId)) return;
    // A 0.15.0 sharer drops `screen:<us>` both ways on our unwatch, its
    // decryptor of OUR share included.
    final keyless = _shareMarks[peerId] == false && _watchesDirect(peerId);
    _watchConnectTimers.remove(peerId)?.cancel();
    _routeReprobeTimers.remove(peerId)?.cancel();
    _lastRouteHintSent.remove(peerId);

    final watching = {...state.watchingScreenShares}..remove(peerId);

    // Before closing the service, so the UI never renders a torn-down renderer.
    if (state.focusedScreenSharePeerId == peerId &&
        state.focusedSourceType == 'screen') {
      final localPeerId = ref.read(identityProvider).peerId ?? '';
      final nextWatched = state.peerScreenSharing.entries
          .where((e) => e.value && watching.contains(e.key))
          .map((e) => e.key)
          .firstOrNull;
      // The next live share, else everyone: a camera never takes focus on
      // its own.
      final nextFocus =
          nextWatched ?? (state.isScreenSharing ? localPeerId : null);
      state = state.copyWith(
        watchingScreenShares: watching,
        focusedScreenSharePeerId: nextFocus,
        clearFocusedSharer: nextFocus == null,
        focusedSourceType: 'screen',
      );
    } else {
      state = state.copyWith(
        watchingScreenShares: watching,
      );
    }

    // Detaches from a forwarder that served it and withdraws our forwarding
    // offer for that origin. Its close is awaited only after the signal below:
    // a Watch pressed during it must not be taken back.
    final released = _releaseWatch(peerId);
    try {
      if (state.isInVoiceChannel) {
        network_api
            .voiceChannelSendSignal(
              serverId: state.currentServerId!,
              channelId: state.currentChannelId!,
              peerId: peerId,
              signalType: 'screen_watch',
              payload: jsonEncode({'want': false}),
            )
            .catchError((_) {});
      }
    } finally {
      // Whatever the signal did, or a failed release would reach nobody.
      await released;
    }
    if (keyless) _reofferAfterOldDrop(peerId);
  }

  void _toast(String message, HollowToastType type) {
    final overlay = hollowNavigatorKey.currentState?.overlay;
    final overlayContext = overlay?.context;
    if (overlay == null || overlayContext == null || !overlayContext.mounted) {
      return;
    }
    HollowToast.show(overlayContext, message, type: type, overlayState: overlay);
  }

  void _broadcastScreenState(bool enabled) {
    if (!state.isInVoiceChannel) return;
    // Device-keyed set: skip both our id forms (see _broadcastAudioState).
    final localMaster = ref.read(identityProvider).peerId ?? '';
    final localDevice = _service?.localPeerId ?? _myDevicePeerId ?? '';
    final peers = state.getParticipants(
        state.currentServerId!, state.currentChannelId!);
    final json = <String, dynamic>{'enabled': enabled};
    if (enabled && state.screenShareLabel != null) {
      json['quality'] = state.screenShareLabel;
    }
    final payload = jsonEncode(json);
    for (final peerId in peers) {
      if (peerId == localMaster || peerId == localDevice) continue;
      network_api.voiceChannelSendSignal(
        serverId: state.currentServerId!,
        channelId: state.currentChannelId!,
        peerId: peerId,
        signalType: 'screen_state',
        payload: payload,
      );
    }
  }

  /// Drop the SFrame cryptors bound to (now closing) screen share PCs for
  /// [peerId], both directions. enableFor* is idempotent per (participant,
  /// kind), so without this a RESTARTED share keeps cryptors bound to the dead
  /// PC and goes untransformed.
  Future<void> _dropShareCryptors(String peerId) async {
    await _dropShareSenders(peerId);
    await _dropShareReceivers(peerId);
  }

  /// Drops only the cryptors of a share leg WE send to [peerId]. The leg that
  /// brings [peerId]'s own share to us has the same name (`screen:<peer>`),
  /// and a drop of both froze that share for us (#194).
  Future<void> _dropShareSenders(String peerId) async {
    try {
      await _service?.frameCryptor?.disableSendersFor('screen:$peerId');
    } catch (e) {
      debugPrint('[HOLLOW-VC] dropShareSenders($peerId) failed: $e');
    }
  }

  /// The cryptor name of [leg], our ingest to [forwarderId]: its own, since a
  /// name shared with the leg that replaces it let the old one's late drop
  /// unseal the new one, and a forwarder reads an unsealed share.
  String _ingestName(ScreenShareService leg, String forwarderId) =>
      _ingestNames[leg] ??= ingestCryptorName(forwarderId, ++_ingestLegs);
  final Expando<String> _ingestNames = Expando();
  int _ingestLegs = 0;

  /// Ingest legs on their way out, each still under its cryptor.
  final Set<Future<void>> _closingIngests = {};

  /// Closes [leg], our ingest to [forwarderId], and only then drops its
  /// cryptor. Never throws. A close that throws keeps the seal, since the leg
  /// may still send; [ScreenShareService.close] itself throws none of its
  /// native failures, so after one of those the cryptor does go.
  Future<void> _closeIngest(ScreenShareService leg, String forwarderId) {
    final sframe = _service?.frameCryptor;
    final name = _ingestName(leg, forwarderId);
    late final Future<void> closing;
    closing = () async {
      try {
        await leg.close();
        await sframe?.disableSendersFor(name);
      } catch (e) {
        debugPrint('[HOLLOW-VC] ingest leg to $forwarderId '
            'failed to close: $e');
      }
    }()
        .whenComplete(() => _closingIngests.remove(closing));
    _closingIngests.add(closing);
    return closing;
  }

  /// Drops only the decryptors of a share leg [peerId] originated to us.
  Future<void> _dropShareReceivers(String peerId) async {
    try {
      await _service?.frameCryptor?.disableReceiversFor('screen:$peerId');
    } catch (e) {
      debugPrint('[HOLLOW-VC] dropShareReceivers($peerId) failed: $e');
    }
  }

  /// Where focus goes when the focused share ends: the next share we watch,
  /// else our own, else everyone. Our own first would close a full screen
  /// while another share we watch could fill it (#194).
  String? _nextShareFocus(
      Map<String, bool> sharing, Set<String> watching) {
    final watched = sharing.entries
        .where((e) => e.value && watching.contains(e.key))
        .map((e) => e.key)
        .firstOrNull;
    if (watched != null) return watched;
    return state.isScreenSharing ? ref.read(identityProvider).peerId ?? '' : null;
  }

  /// [originPeer]'s own share ended: our watch of it goes, and nothing of
  /// what they do with OUR share (they may still watch it, or forward it).
  /// Handling a share's end like the person leaving tore down our leg to them
  /// and froze our share on their screen (#194).
  Future<void> _endWatchOfShare(String originPeer) async {
    // A 0.15.0 sharer that served us directly dropped `screen:<us>` both ways
    // as it stopped: its watch of OUR share has no decryptor any more.
    final keyless = _shareMarks[originPeer] == false && _watchesDirect(originPeer);
    _shareRewatches.remove(originPeer);
    _shareTrackOff.remove(originPeer);
    _forgetDecryptFailures(originPeer);
    await _releaseWatch(originPeer);
    if (keyless) _reofferAfterOldDrop(originPeer);
  }

  /// Whether [originPeer]'s share reaches us on its own direct leg.
  bool _watchesDirect(String originPeer) =>
      _incomingScreenShares.containsKey(originPeer) &&
      !_screenAssignments.containsKey(originPeer);

  /// Lets go of our watch of [originPeer]'s share: the incoming leg, its
  /// decryptors, the forwarder we were attached to, and the bookkeeping.
  /// Sends nothing to the sharer.
  Future<void> _releaseWatch(String originPeer) async {
    _forgetWatchOf(originPeer);
    _earlyScreenIce.remove('incoming:$originPeer');
    _selfAttachRetried.remove(originPeer);
    final incoming = _incomingScreenShares.remove(originPeer);
    _incomingShareOrigins.remove(originPeer);
    ref.read(vcShareRouteProvider.notifier).setFor(originPeer, null);
    // Queued before the first await: a re-watch landing during the close
    // makes its decryptor after this drop, never before it.
    final dropped = incoming == null ? null : _dropShareReceivers(originPeer);
    final assignment = _screenAssignments.remove(originPeer);
    if (assignment != null) {
      network_api
          .forwarderSendSignal(
            forwarderPeerId: assignment.forwarder,
            signalType: 'fwd_detach',
            payload: jsonEncode({
              'origin': {
                'peer': originPeer,
                'kind': assignment.kind,
                'stream': assignment.stream,
              },
            }),
          )
          .catchError((_) {});
      _maybeLeaveFwdRoom(assignment.forwarder);
    }
    await incoming?.close();
    await dropped;
  }

  /// [viewer], a 0.15.0 build, dropped its decryptor of our share (#194):
  /// once its drop has settled, a direct leg is offered afresh (its attach
  /// makes a new one); on a branch it is taken off, as 0.15.0 itself does, so
  /// its leg ends and its own ladder watches again.
  void _reofferAfterOldDrop(String viewer) {
    final session = _shareSessionId;
    if (session == null) return;
    unawaited(Future<void>.delayed(oldPeerDropSettle, () async {
      if (_shareSessionId != session || _shareEnding) return;
      if (!_watchers.contains(viewer)) return;
      if (_outgoingScreenShares.containsKey(viewer)) {
        _vcLog('[HOLLOW-VC] $viewer runs the old share rule and dropped its '
            'decryptor of our share; offering its leg again');
        await _sendScreenShareToPeer(viewer);
        return;
      }
      final branch = _branchOf(viewer);
      if (branch == null) return;
      _vcLog('[HOLLOW-VC] $viewer runs the old share rule and dropped its '
          'decryptor of our share; taking it off the branch to re-watch');
      _watchers.remove(viewer);
      _syncWatchers();
      _watcherDisplays.remove(viewer);
      _watcherRoutes.remove(viewer);
      await _removeViewerFromBranch(branch, viewer);
    }));
  }

  /// Watches [originPeer]'s share again from scratch: the sharer closes its
  /// leg and offers a new one, with fresh cryptors at both ends. Focus stays
  /// where it was (a rebuild is no click).
  void _rewatchShare(String originPeer) {
    if (!state.watchingScreenShares.contains(originPeer)) return;
    final spent = _shareRewatches[originPeer] ?? 0;
    if (spent >= 3) return;
    _shareRewatches[originPeer] = spent + 1;
    _vcLog('[HOLLOW-VC] Watching $originPeer\'s share again '
        '(rebuild ${spent + 1} of 3)');
    _watchAfresh(originPeer);
  }

  /// Sharers whose sound does not open on a leg of ours, until that share ends.
  final Set<String> _shareTrackOff = {};

  bool _takesShareTrack(String sharer) =>
      ShareSoundSupport.canPlay && !_shareTrackOff.contains(sharer);

  /// The sound of [originPeer]'s share does not open on its leg: watched again
  /// without it, which brings it over the data channel. Once a share, and
  /// beside the three re-watches, or a spent count would leave it silent.
  void _dropShareTrack(String originPeer) {
    if (!state.watchingScreenShares.contains(originPeer)) return;
    if (!_shareTrackOff.add(originPeer)) return;
    _vcLog('[HOLLOW-VC] Watching $originPeer\'s share again, its sound over '
        'the data channel');
    _watchAfresh(originPeer);
  }

  void _watchAfresh(String originPeer) {
    final focus = state.focusedScreenSharePeerId;
    final focusType = state.focusedSourceType;
    unawaited(() async {
      await stopWatchingScreenShare(originPeer);
      await Future<void>.delayed(oldPeerDropSettle);
      if (!state.isInVoiceChannel ||
          state.peerScreenSharing[originPeer] != true ||
          state.watchingScreenShares.contains(originPeer)) {
        return;
      }
      await watchScreenShare(originPeer);
      if (focus != originPeer &&
          state.focusedScreenSharePeerId == originPeer) {
        state = focus == null
            ? state.copyWith(clearFocusedSharer: true)
            : state.copyWith(
                focusedScreenSharePeerId: focus, focusedSourceType: focusType);
      }
    }());
  }

  /// The leg that brought [originPeer]'s share failed for good: fresh legs at
  /// both ends (a repeated watch alone is a cap change to a sharer that still
  /// holds its end), and after the last try no tile that stays black.
  void _replaceFailedShareLeg(String originPeer) {
    if (!state.isInVoiceChannel) return;
    // The originator stopped sharing: a clean end, not a failure.
    if (state.peerScreenSharing[originPeer] != true) return;
    if ((_shareRewatches[originPeer] ?? 0) < 3) {
      _rewatchShare(originPeer);
      return;
    }
    _vcLog('[HOLLOW-VC] The share from $originPeer failed for the last time — '
        'no longer watching it');
    unawaited(stopWatchingScreenShare(originPeer).catchError((Object _) {}));
    _toast("Couldn't connect to the screen share", HollowToastType.error);
  }

  /// Viewer-side bookkeeping for [originPeer]'s share: timers, route hints,
  /// the forwarding offer and the ladder counters.
  void _forgetWatchOf(String originPeer) {
    _watchConnectTimers.remove(originPeer)?.cancel();
    _feedsDeclined.remove(originPeer);
    _routeReprobeTimers.remove(originPeer)?.cancel();
    _lastRouteHintSent.remove(originPeer);
    network_api
        .setForwarderExpectation(
            originPeer: originPeer, kind: 'screen', active: false)
        .catchError((_) {});
    _fwdFallbackCount.remove(originPeer);
    _assignRefusals.remove(originPeer);
    _directRerequestCount.remove(originPeer);
  }

  /// [peerId] left the call: their share, their watch of ours, the legs and
  /// branches they were part of.
  Future<void> _cleanupPeerScreenShare(String peerId) async {
    _forgetWatchOf(peerId);
    _shareMarks.remove(peerId);
    _shareRewatches.remove(peerId);
    _shareTrackOff.remove(peerId);
    _forgetDecryptFailures(peerId);
    _watchers.remove(peerId);
    _syncWatchers();
    _watcherDisplays.remove(peerId);
    _watcherRoutes.remove(peerId);
    // A vanished PEER FORWARDER takes its whole branch down, but PRESENCE CAN
    // FLAP: the relay's ghost-socket eviction broadcasts PeerLeft while the
    // same peer's live socket is still in the room. When the branch has a live
    // ingest leg the LEG is the truth, and its onDisconnected reverts instead.
    final memberBranch = _branchOf(peerId);
    if (memberBranch != null) {
      await _removeViewerFromBranch(memberBranch, peerId);
    }
    final headedBranch = _fwdBranches[peerId];
    if (headedBranch != null) {
      if (headedBranch.ingest == null) {
        await _revertBranchViewersToDirect(headedBranch);
      } else {
        _vcLog('[HOLLOW-VC] Presence drop for forwarder $peerId ignored — '
            'its ingest leg is alive (ghost-eviction flap tolerance)');
      }
    }
    // Incoming shares are ORIGINATOR-keyed: drop the share this peer originated
    // AND any share it was DELIVERING (equal on direct legs).
    final originsToDrop = <String>{
      if (_incomingScreenShares.containsKey(peerId)) peerId,
      ..._incomingShareOrigins.entries
          .where((e) => e.value.deliverer == peerId)
          .map((e) => e.key),
    };
    for (final origin in originsToDrop) {
      // PRESENCE-FLAP TOLERANCE: if the stream this peer DELIVERS is still
      // rendering, the media leg is the truth. A genuinely dead deliverer kills
      // the leg within seconds and its onDisconnected walks the ladder.
      if (origin != peerId &&
          _incomingScreenShares[origin]?.remoteRenderer != null &&
          state.watchingScreenShares.contains(origin)) {
        _vcLog('[HOLLOW-VC] Presence drop for deliverer $peerId ignored — '
            'stream from $origin still rendering');
        continue;
      }
      final incoming = _incomingScreenShares.remove(origin);
      _incomingShareOrigins.remove(origin);
      ref.read(vcShareRouteProvider.notifier).setFor(origin, null);
      if (incoming != null) {
        await incoming.close();
        await _dropShareReceivers(origin);
      }
      // [peerId] was only the DELIVERER: the originator is still sharing, so
      // losing the deliverer must never strand the watch. The re-watch rides the
      // relay, so it heals even while the direct audio PC to the sharer is down.
      if (origin != peerId &&
          state.watchingScreenShares.contains(origin) &&
          state.peerScreenSharing[origin] == true) {
        _fallbackToDirect(origin);
      }
    }
    // Close outgoing screen share to this peer (viewer-keyed transport leg).
    // The drop is idempotent, so a double drop is harmless.
    final outgoing = _outgoingScreenShares.remove(peerId);
    if (outgoing != null) {
      await outgoing.close();
      await _dropShareSenders(peerId);
    }
    final watching = state.watchingScreenShares.contains(peerId)
        ? ({...state.watchingScreenShares}..remove(peerId))
        : state.watchingScreenShares;
    if (state.peerScreenSharing.containsKey(peerId)) {
      final sharing = Map.of(state.peerScreenSharing)..remove(peerId);
      // If the removed peer was focused, switch to another WATCHED sharer.
      if (state.focusedScreenSharePeerId == peerId) {
        final nextFocus = _nextShareFocus(sharing, watching);
        state = state.copyWith(
          peerScreenSharing: sharing,
          watchingScreenShares: watching,
          focusedScreenSharePeerId: nextFocus,
          clearFocusedSharer: nextFocus == null,
        );
      } else {
        state = state.copyWith(
          peerScreenSharing: sharing,
          watchingScreenShares: watching,
        );
      }
    } else if (!identical(watching, state.watchingScreenShares)) {
      state = state.copyWith(watchingScreenShares: watching);
    }
  }

  /// [watched] = the shares we watched when the call ended.
  Future<void> _cleanupAllScreenShares(Set<String> watched) async {
    _screenTrackPoller?.cancel();
    _screenTrackPoller = null;

    for (final t in _watchConnectTimers.values) {
      t.cancel();
    }
    _watchConnectTimers.clear();
    for (final t in _routeReprobeTimers.values) {
      t.cancel();
    }
    _routeReprobeTimers.clear();
    _lastRouteHintSent.clear();
    _watchers.clear();
    _syncWatchers();
    _watcherDisplays.clear();

    // Leaving the channel drops every forwarder relationship; presence in the
    // fwd room is the forwarder's own cleanup signal too.
    _watcherRoutes.clear();
    _viewerFwdFailures.clear();
    _viewerFwdRefusals.clear();
    _feedsDeclined.clear();
    await _teardownAllBranches(unregister: true, demote: false);
    for (final origin in _screenAssignments.keys) {
      network_api
          .setForwarderExpectation(
              originPeer: origin, kind: 'screen', active: false)
          .catchError((_) {});
    }
    for (final origin in watched) {
      network_api
          .setForwarderExpectation(
              originPeer: origin, kind: 'screen', active: false)
          .catchError((_) {});
    }
    final fwdRooms =
        _screenAssignments.values.map((a) => a.forwarder).toSet();
    _screenAssignments.clear();
    _fwdFallbackCount.clear();
    _assignRefusals.clear();
    _directRerequestCount.clear();
    _shareTrackOff.clear();
    _selfAttachRetried.clear();
    for (final fwd in fwdRooms) {
      _maybeLeaveFwdRoom(fwd);
    }

    final allSharePeers = <String>{
      ..._outgoingScreenShares.keys,
      ..._incomingScreenShares.keys,
    };
    // Taken out of the maps before any await: a watch or share ending while
    // these close would otherwise mutate the map under the loop.
    final shares = [
      ..._outgoingScreenShares.values,
      ..._incomingScreenShares.values,
    ];
    _outgoingScreenShares.clear();
    _incomingScreenShares.clear();
    for (final service in shares) {
      try {
        await service.close();
      } catch (e) {
        debugPrint('[HOLLOW-VC] screen share close failed: $e');
      }
    }
    _incomingShareOrigins.clear();
    _shareSessionId = null;
    _shareOriginPeer = null;
    for (final peerId in allSharePeers) {
      await _dropShareCryptors(peerId);
    }

    if (_localScreenPreviewRenderer != null) {
      _localScreenPreviewRenderer!.srcObject = null;
      await _localScreenPreviewRenderer!.dispose();
      _localScreenPreviewRenderer = null;
    }

    for (final t in _screenCaptureStream?.getTracks() ?? []) {
      try { await t.stop(); } catch (_) {}
    }
    await _screenCaptureStream?.dispose();
    _screenCaptureStream = null;
    _earlyScreenIce.clear();

    state = state.copyWith(
      isScreenSharing: false,
      peerScreenSharing: const {},
      watchingScreenShares: const {},
      isGridView: false,
      clearFocusedSharer: true,
    );
  }

  /// Poll the screen capture track to detect window close (every 2s).
  void _startScreenTrackPoller() {
    _screenTrackPoller?.cancel();
    bool stopping = false;
    _screenTrackPoller = Timer.periodic(const Duration(seconds: 2), (_) async {
      if (stopping) return;
      if (_screenCaptureStream == null) {
        _screenTrackPoller?.cancel();
        return;
      }
      final tracks = _screenCaptureStream!.getVideoTracks();
      if (tracks.isEmpty || tracks.first.muted == true) {
        stopping = true;
        debugPrint('[HOLLOW-VC] Screen track ended — stopping share');
        _screenTrackPoller?.cancel();
        await stopScreenShare();
      }
    });
  }

  /// Handle MLS epoch change — rotate SFrame key for voice E2EE.
  ///
  /// `channelId == null` is the server-wide group key; a non-null one is a
  /// restricted channel's MLS subgroup key and applies only to that channel.
  Future<void> onEpochChanged(
      String serverId, int epoch, Uint8List sframeKey,
      {String? channelId}) async {
    // Always cache — the event may arrive before onLocalJoined sets currentServerId.
    _sframeKeys[_sframeCacheKey(serverId, channelId)] =
        (epoch: epoch, key: Uint8List.fromList(sframeKey));

    if (state.currentServerId != serverId) return;
    if (!state.isInVoiceChannel || _service == null) return;

    if (channelId != null && state.currentChannelId != channelId) return;

    // Which group's key goes on is the room's own matter, never this event's.
    await _keyRoom();
    await _sealShareLegs();
  }

  /// A share started before the FIRST key has no cryptors yet: enables them
  /// (idempotent; rotateKey already re-indexed existing share cryptors).
  Future<void> _sealShareLegs() async {
    final fc = _service?.frameCryptor;
    if (fc != null && fc.isEnabled) {
      // Copies: a leg added or removed during these awaits would throw under
      // a live loop and skip the rest. A leg gone meanwhile is skipped, so no
      // cryptor lands on a closed leg after its drop.
      for (final e in _outgoingScreenShares.entries.toList()) {
        if (!identical(_outgoingScreenShares[e.key], e.value)) continue;
        if (e.value.pc != null) {
          await _enableSframeOnScreenSharePc(e.value.pc!, fc, e.key,
              isSender: true);
        }
      }
      for (final e in _incomingScreenShares.entries.toList()) {
        if (!identical(_incomingScreenShares[e.key], e.value)) continue;
        if (e.value.pc != null) {
          await _enableSframeOnScreenSharePc(e.value.pc!, fc, e.key,
              isSender: false);
        }
      }
      // FORWARDER BRANCH INGEST LEGS TOO: they live outside the two maps above,
      // and an ingest sender that misses a rotation keeps encrypting under the
      // OLD index - every viewer behind that forwarder goes MissingKey/black.
      for (final b in _fwdBranches.values.toList()) {
        if (!identical(_fwdBranches[b.forwarderId], b)) continue;
        final ingest = b.ingest;
        final ingestPc = ingest?.pc;
        if (ingestPc != null) {
          await _enableSframeOnScreenSharePc(ingestPc, fc, b.forwarderId,
              isSender: true, ingestName: _ingestName(ingest!, b.forwarderId));
        }
      }
    }
  }

  /// Cryptor state transition from the service. Failure states arm the heal
  /// timer; recovery states clear the tracking.
  void _onSframeCryptorState(
      String peerId, String kind, bool isReceiver, FrameCryptorState st) {
    if (kind.startsWith('screen_')) {
      _onShareCryptorState(peerId, kind, isReceiver, st);
      return;
    }
    final key = '$peerId|$kind|${isReceiver ? 'rx' : 'tx'}';
    if (FrameCryptorService.isFailureState(st)) {
      _sframeFailures.putIfAbsent(key, () => DateTime.now());
      _sframeHealTimer ??= Timer.periodic(
          const Duration(seconds: 2), (_) => _sframeHealTick());
      // MissingKey on a RECEIVER means "the frame wants a key slot I don't hold":
      // the join-order epoch race signature. Fire the cheap heal now instead of
      // waiting for ladder step 2; the normal ladder stays the backstop.
      if (st == FrameCryptorState.FrameCryptorStateMissingKey && isReceiver) {
        final last = _sframeMissingKeyPings[peerId];
        if (last == null ||
            DateTime.now().difference(last) >= const Duration(seconds: 5)) {
          _sframeMissingKeyPings[peerId] = DateTime.now();
          debugPrint(
              '[HOLLOW-VC] MissingKey fast-path: immediate heal ping for $peerId');
          _sframeHealRust(peerId, escalate: false);
        }
      }
    } else {
      final wasFailing = _sframeFailures.remove(key) != null;
      if (wasFailing &&
          !_sframeFailures.keys.any((k) => k.startsWith('$peerId|'))) {
        debugPrint('[HOLLOW-VC] SFrame healed for $peerId '
            '(step ${_sframeHealProgress[peerId]?.step ?? 0} was enough)');
        _sframeHealProgress.remove(peerId);
        _sframeEscalations.remove(peerId);
      }
    }
  }

  /// A share's cryptor never runs the MLS heal ladder: when only a share
  /// fails to open, the group key is fine and its LEG lost a cryptor (a
  /// 0.15.0 peer drops both directions), which no leaf repair brings back. A
  /// decryptor still failing after [shareDecryptGrace] watches its share again.
  void _onShareCryptorState(String originPeer, String kind, bool isReceiver,
      FrameCryptorState st) {
    if (!isReceiver) return;
    // Per kind: a picture that opens says nothing of a sound that does not.
    final of = '$originPeer|$kind';
    if (!FrameCryptorService.isFailureState(st)) {
      _shareDecryptGrace.remove(of)?.cancel();
      return;
    }
    _shareDecryptGrace[of] ??= Timer(shareDecryptGrace, () {
      _shareDecryptGrace.remove(of);
      _vcLog('[HOLLOW-VC] Share from $originPeer still fails to decrypt ($kind)');
      kind == kShareSoundKind
          ? _dropShareTrack(originPeer)
          : _rewatchShare(originPeer);
    });
  }

  void _forgetDecryptFailures(String originPeer) {
    for (final kind in const ['screen_video', kShareSoundKind]) {
      _shareDecryptGrace.remove('$originPeer|$kind')?.cancel();
    }
  }

  @visibleForTesting
  void debugCryptorState(
          String peerId, String kind, bool isReceiver, FrameCryptorState st) =>
      _onSframeCryptorState(peerId, kind, isReceiver, st);

  @visibleForTesting
  void debugHeardShareSdp(String peerId, String sdp) =>
      _shareMarks[peerId] = sdpMarksShareSframe(sdp);

  @visibleForTesting
  bool debugAssignedToForwarder(String originPeer) =>
      _screenAssignments.containsKey(originPeer);

  /// Drop all heal tracking (channel leave / service teardown).
  void _resetSframeHeal() {
    for (final t in _shareDecryptGrace.values) {
      t.cancel();
    }
    _shareDecryptGrace.clear();
    _sframeHealTimer?.cancel();
    _sframeHealTimer = null;
    _sframeKeylessTimer?.cancel();
    _sframeKeylessTimer = null;
    _sframeKeylessTicks = 0;
    _sframeKeylessAskedAt = null;
    _sframeFailures.clear();
    _sframeHealProgress.clear();
    _sframeEscalations.clear();
    _sframeMissingKeyPings.clear();
  }

  void _armSframeKeylessWatchdog() {
    _sframeKeylessTimer?.cancel();
    _sframeKeylessTicks = 0;
    _sframeKeylessTimer =
        Timer.periodic(const Duration(seconds: 5), (_) => _sframeKeylessTick());
  }

  /// A voice is still silent for want of any room key. The watchdog asks every
  /// 5 s after a join; once it has stopped, this asks twice a minute.
  void _onVoiceKeyless() {
    final now = DateTime.now();
    final last = _sframeKeylessAskedAt;
    if (!state.isInVoiceChannel ||
        _sframeKeylessTimer != null ||
        (last != null && now.difference(last) < const Duration(seconds: 30))) {
      return;
    }
    _sframeKeylessAskedAt = now;
    _sframeHealRust('', escalate: false);
  }

  void _sframeKeylessTick() {
    final svc = _service;
    if (!state.isInVoiceChannel || svc == null) {
      _sframeKeylessTimer?.cancel();
      _sframeKeylessTimer = null;
      return;
    }
    if (svc.frameCryptor?.isEnabled == true && _roomKeying?.missing != true) {
      // First key landed — the cryptor-state heal ladder owns recovery now.
      _sframeKeylessTimer?.cancel();
      _sframeKeylessTimer = null;
      return;
    }
    _sframeKeylessTicks++;
    if (_sframeKeylessTicks > 24) {
      // ~2 min without a key: [_onVoiceKeyless] goes on for the voices waiting.
      if (svc.frameCryptor?.isEnabled != true) {
        _sframeKeylessTimer?.cancel();
        _sframeKeylessTimer = null;
        return;
      }
      // On an earlier key every voice has its decryptor, so none of them asks,
      // while whoever moved on is not heard and does not hear us.
      if (_sframeKeylessTicks % 6 != 0) return;
    }
    debugPrint('[HOLLOW-VC] SFrame keyless after join '
        '(tick $_sframeKeylessTicks) — nudging Rust for the group key');
    // Rust's group-less heal branch re-requests the MLS bootstrap; peerId unused.
    _sframeHealRust('', escalate: false);
  }

  @visibleForTesting
  void debugSframeKeylessTick() => _sframeKeylessTick();

  Future<void> _sframeHealTick() async {
    if (!state.isInVoiceChannel || _service == null) {
      _resetSframeHeal();
      return;
    }
    if (_sframeFailures.isEmpty) {
      _sframeHealTimer?.cancel();
      _sframeHealTimer = null;
      return;
    }
    final now = DateTime.now();
    final failingPeers = <String, DateTime>{};
    _sframeFailures.forEach((k, t) {
      final peer = k.substring(0, k.indexOf('|'));
      final cur = failingPeers[peer];
      if (cur == null || t.isBefore(cur)) failingPeers[peer] = t;
    });
    for (final e in failingPeers.entries) {
      final peerId = e.key;
      // Give normal epoch-rotation races a moment to settle on their own.
      if (now.difference(e.value) < const Duration(seconds: 2)) continue;
      final prog = _sframeHealProgress[peerId];
      if (prog != null && prog.step >= 4) continue; // gave up on this peer
      if (prog == null) {
        debugPrint('[HOLLOW-VC] SFrame heal 1/3 for $peerId — '
            're-applying key + rebinding receivers');
        await _sframeHealReapply(peerId);
        _sframeHealProgress[peerId] = (step: 1, at: DateTime.now());
      } else if (prog.step == 1 &&
          now.difference(prog.at) >= const Duration(seconds: 4)) {
        debugPrint('[HOLLOW-VC] SFrame heal 2/3 for $peerId — '
            'asking Rust to re-emit the MLS key');
        _sframeHealRust(peerId, escalate: false);
        _sframeHealProgress[peerId] = (step: 2, at: DateTime.now());
      } else if (prog.step >= 2 &&
          now.difference(prog.at) >= const Duration(seconds: 8)) {
        final attempts = _sframeEscalations[peerId] ?? 0;
        if (attempts >= _kMaxSframeEscalations) {
          // Further escalation would just churn the server MLS group.
          debugPrint('[HOLLOW-VC] SFrame heal for $peerId exhausted '
              '($attempts escalations) — giving up on this peer');
          _sframeHealProgress[peerId] = (step: 4, at: DateTime.now());
          continue;
        }
        final cooldownOk = _lastSframeEscalateAt == null ||
            now.difference(_lastSframeEscalateAt!) >=
                const Duration(seconds: 60);
        if (cooldownOk) {
          debugPrint('[HOLLOW-VC] SFrame heal 3/3 for $peerId — '
              'requesting MLS re-bootstrap');
          _lastSframeEscalateAt = DateTime.now();
          _sframeEscalations[peerId] = attempts + 1;
          _sframeHealRust(peerId, escalate: true);
          _sframeHealProgress[peerId] = (step: 3, at: DateTime.now());
        } else {
          // Escalation on cooldown - keep cycling the cheap re-emit, which is
          // also what re-keys US after the authority re-added our leaves.
          _sframeHealRust(peerId, escalate: false);
          _sframeHealProgress[peerId] = (step: 2, at: DateTime.now());
        }
      }
    }
  }

  /// Heal step 1: re-apply the cached key and rebind the peer's receiver cryptors.
  Future<void> _sframeHealReapply(String peerId) async {
    final svc = _service;
    if (!state.isInVoiceChannel || svc == null) return;
    await _keyRoom(force: true);
    await svc.rebindReceiversFor(peerId);
    // Share-PC cryptors live under 'screen:$peerId' and [_ingestName],
    // which the voice rebind above cannot reach (setKeyIndexForPeer prefix-matches '$peerId:').
    final fc = svc.frameCryptor;
    if (fc != null) {
      final incomingPc = _incomingScreenShares[peerId]?.pc;
      if (incomingPc != null) {
        await _enableSframeOnScreenSharePc(incomingPc, fc, peerId,
            isSender: false);
      }
      final outgoingPc = _outgoingScreenShares[peerId]?.pc;
      if (outgoingPc != null) {
        await _enableSframeOnScreenSharePc(outgoingPc, fc, peerId,
            isSender: true);
      }
      // A peer served THROUGH a branch needs the branch's ingest sender healed
      // too - it lives outside the two maps above.
      final ingest = _fwdBranches[peerId]?.ingest;
      final ingestPc = ingest?.pc;
      if (ingestPc != null) {
        await _enableSframeOnScreenSharePc(ingestPc, fc, peerId,
            isSender: true, ingestName: _ingestName(ingest!, peerId));
      }
    }
  }

  /// Heal steps 2/3: hand over to Rust (re-export + re-emit the current MLS
  /// key; with [escalate] also re-bootstrap the group / re-add the peer).
  void _sframeHealRust(String peerId, {required bool escalate}) {
    final sid = state.currentServerId;
    final cid = state.currentChannelId;
    if (sid == null || cid == null) return;
    network_api
        .voiceSframeHeal(
            serverId: sid, channelId: cid, peerId: peerId, escalate: escalate)
        .catchError((_) {});
  }

  /// Handle voice channel mode change (mesh <-> gossip).
  Future<void> onModeChanged(
    String serverId,
    String channelId,
    String mode,
    List<String> gossipNeighbors,
  ) async {
    if (!state.isInVoiceChannel) return;
    if (state.currentServerId != serverId ||
        state.currentChannelId != channelId) {
      return;
    }

    final neighborSet = gossipNeighbors.toSet();
    final oldMode = state.voiceMode;

    debugPrint(
        '[HOLLOW-VC] Mode: $oldMode → $mode (${gossipNeighbors.length} gossip neighbors)');

    state = state.copyWith(
      voiceMode: mode,
      gossipNeighbors: neighborSet,
    );

    if (_service == null) return;
    // Self-skip must use the ROUTABLE DEVICE id: participant sets and gossip
    // neighbor lists are device-keyed. The master id is a legacy belt.
    final localPeerId = _service!.localPeerId;
    final localMaster = ref.read(identityProvider).peerId ?? '';
    bool isLocal(String id) => id == localPeerId || id == localMaster;

    if (mode == 'gossip' && oldMode == 'mesh') {
      final existing = state.getParticipants(serverId, channelId);
      for (final peerId in existing) {
        if (isLocal(peerId)) continue;
        if (!neighborSet.contains(peerId)) {
          debugPrint('[HOLLOW-VC] Gossip: closing non-neighbor $peerId');
          await _service!.onPeerLeftMyChannel(peerId);
        }
      }
      for (final peerId in neighborSet) {
        if (isLocal(peerId)) continue;
        await _service!.onPeerJoinedMyChannel(peerId);
      }
      _service!.gossipMode = true;
      _service!.gossipNeighbors = neighborSet;
    } else if (mode == 'mesh' && oldMode == 'gossip') {
      _service!.gossipMode = false;
      _service!.gossipNeighbors = {};
      final existing = state.getParticipants(serverId, channelId);
      for (final peerId in existing) {
        if (isLocal(peerId)) continue;
        await _service!.onPeerJoinedMyChannel(peerId);
      }
    } else if (mode == 'gossip') {
      _service!.gossipNeighbors = neighborSet;
      final currentPeers = _service!.connectedPeerIds;
      for (final peerId in currentPeers) {
        if (!neighborSet.contains(peerId)) {
          debugPrint('[HOLLOW-VC] Gossip update: closing non-neighbor $peerId');
          await _service!.onPeerLeftMyChannel(peerId);
        }
      }
      for (final peerId in neighborSet) {
        if (isLocal(peerId)) continue;
        await _service!.onPeerJoinedMyChannel(peerId);
      }
    }
  }

  Map<String, Map<String, Set<String>>> _deepCopyParticipants() {
    return state.participants.map(
      (sid, channels) => MapEntry(
        sid,
        channels.map(
          (cid, peers) => MapEntry(cid, {...peers}),
        ),
      ),
    );
  }

  /// Puts our SFrame cryptors on a share leg's senders, or its receivers.
  ///
  /// [ingestName] marks our ingest leg to the forwarder [peerId] and names its
  /// cryptors apart from every other leg to it. Such a leg runs sealed or not
  /// at all: true means it is.
  ///
  /// [ownsLeg] marks a leg being BUILT: each of its senders must end up under
  /// our cryptor, taking its slot over from a cryptor left on another sender
  /// while the leg is still the one in its slot. False then means a sender
  /// would leave unsealed and the leg must not be offered.
  Future<bool> _enableSframeOnScreenSharePc(
      RTCPeerConnection pc, FrameCryptorService frameCryptor,
      String peerId, {required bool isSender, String? ingestName,
      bool Function()? ownsLeg}) async {
    assert(isSender || ingestName == null);
    // No key material (MLS-less server): leave the share PC untransformed on
    // BOTH sides. A keyless sender cryptor silently DROPS every frame, and a
    // one-sided enable was the asymmetry behind issue #27.
    if (!frameCryptor.isEnabled) {
      debugPrint('[HOLLOW-VC] No SFrame key yet — share PC stays untransformed (peer=$peerId)');
      return ingestName == null;
    }
    final name = ingestName ?? 'screen:$peerId';
    try {
      if (isSender) {
        final senders = cryptorTargets(await pc.getSenders(),
            (RTCRtpSender s) => s.senderId, (RTCRtpSender s) => s.track);
        for (final sender in senders) {
          final kind = 'screen_${sender.track?.kind ?? 'video'}';
          await frameCryptor.enableForSender(name, sender, kind: kind);
          if (ownsLeg == null || frameCryptor.encrypts(name, sender, kind: kind)) {
            continue;
          }
          // The slot held a cryptor on a sender that is gone: a late enable
          // of a closed leg landed after its drop (#214).
          if (!ownsLeg()) return false;
          await frameCryptor.rebindSender(name, sender,
              kind: kind, fresh: true);
          if (!frameCryptor.encrypts(name, sender, kind: kind)) {
            debugPrint('[HOLLOW-VC] Share leg to $peerId not sealed ($kind)');
            return false;
          }
        }
      } else {
        final receivers = cryptorTargets(await pc.getReceivers(),
            (RTCRtpReceiver r) => r.receiverId, (RTCRtpReceiver r) => r.track);
        for (final receiver in receivers) {
          final kind = receiver.track?.kind ?? 'video';
          await frameCryptor.enableForReceiver(
              'screen:$peerId', receiver, kind: 'screen_$kind');
        }
      }
      // Set key index on newly created cryptors to match the current epoch.
      await frameCryptor.setKeyIndexForPeer(name, frameCryptor.currentKeyIndex);
      debugPrint('[HOLLOW-VC] SFrame enabled on screen share (sender=$isSender, peer=$peerId, keyIndex=${frameCryptor.currentKeyIndex})');
      return true;
    } catch (e) {
      debugPrint('[HOLLOW-VC] Failed to enable SFrame on screen share: $e');
      return ownsLeg == null;
    }
  }
}

/// Which key one room's service runs on; it goes with the service.
class _RoomKeying {
  _RoomKeying(this.service);
  final VoiceChannelService service;

  /// The pass under way, and whether it must look again before it ends.
  Future<void>? pass;
  bool again = false;

  /// The held key last set on [service].
  Uint8List? applied;

  /// The newest key of the room's own group is not on [service], for want of
  /// one or because setting it failed, whatever [service] runs on.
  bool missing = false;
}

final voiceChannelProvider =
    NotifierProvider<VoiceChannelNotifier, VoiceChannelState>(
        VoiceChannelNotifier.new);
