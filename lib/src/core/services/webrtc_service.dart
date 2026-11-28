import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';
import 'dart:math';

import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/services/at_rest.dart';

import 'package:flutter/foundation.dart' show visibleForTesting;
import 'package:flutter_webrtc/flutter_webrtc.dart';

import '../../rust/api/network.dart' as network_api;
import 'ice_privacy.dart';
import 'ice_route_probe.dart';
import 'rtc_signal_pairing.dart';
import 'rtc_stream_intake.dart';
import 'wire_transfer_id.dart';
import 'setup_failure_grace.dart';

/// Chunk size for WebRTC data channel transfers: 64KB is safe across every
/// platform (the SCTP max is around 256KB) and, with getBufferedAmount()
/// backpressure, sends at full speed without overflowing the buffer.
const _kChunkSize = 64 * 1024;

/// Max bytes to buffer in the SCTP send queue before waiting. Well below the
/// 16MB data channel limit, so about four chunks stay in flight at once.
const _kMaxBufferedAmount = 256 * 1024;
const _kTypeFile = 0x00;
const _kTypeShard = 0x01;
const _kTypeShareChunk = 0x02;
const _kTypeContinuation = 0xFF;
const _kTypeScreenAudio = 0x03; // screen share audio (Opus packets)
const _kTypeGossipOp = 0x04; // small gossip frame (CRDT op JSON, Tier 2 scaling)
const _kTypePing = 0xFE; // keepalive ping byte
const _kTypePong = 0xFC; // keepalive pong response byte

/// Which transport a peer connection belongs to.
///
/// [general] is the multiplexed `hollow-data` channel (DM and channel file
/// transfers, vault shards, screen-share audio, gossip) and carries TURN,
/// TURN-ONLY while "Always relay calls" is on. [share] is a SECOND, dedicated
/// connection built from the STUN-only Share config, so Share bytes can never
/// ride the relay (HOLLOW_PLAN §7A). Before the split, Share reused the
/// general connection for anyone you already chat with and silently inherited
/// its TURN candidates.
enum _Lane { general, share }

/// Signal types on the wire. The Share lane has its OWN types instead of a
/// flag on the general ones, so a client that predates the lane fails to parse
/// them and drops them at the envelope layer. Reusing `offer` would make such
/// a client treat a Share offer as a general one and tear down its live
/// `hollow-data` connection over the glare tiebreaker, costing DMs, files and
/// screen audio for a feature it does not have.
const _kSigOffer = 'offer';
const _kSigAnswer = 'answer';
const _kSigIce = 'ice';
const _kSigShareOffer = 'share_offer';
const _kSigShareAnswer = 'share_answer';
const _kSigShareIce = 'share_ice';

/// Idle timeout before closing a peer connection (3x keepalive interval).
const _kIdleTimeout = Duration(seconds: 90);

/// Keepalive ping interval — keeps the data channel alive.
const _kKeepaliveInterval = Duration(seconds: 30);

/// Default ICE servers (STUN only — used if no config injected).
Map<String, dynamic> _defaultIceServers({String domain = 'relay.anonlisten.com'}) => {
  'iceServers': [
    {'urls': 'stun:$domain:3478'},
  ],
};

/// Log to hollow_debug.log (visible in release builds).
void _log(String msg) {
  network_api.logFromDart(message: msg);
}

/// Manages WebRTC peer connections and data channel file streaming.
class WebRtcService {
  final String localPeerId;

  /// Resolves a (possibly per-device) peer_id to its MASTER identity, for the
  /// glare tiebreaker and for pairing an answer or ICE with our offer. The
  /// tiebreaker must compare two ids of the same kind on BOTH peers or it is
  /// not antisymmetric: a multi-device peer can surface as different device
  /// ids on each side, so comparing raw ids lets both sides pick "impolite",
  /// neither answers, and the data channel never opens.
  /// Sockets, sends and connection keys stay on the DEVICE id; never resolve
  /// those.
  final String Function(String peerId) resolveIdentity;

  /// ICE configuration (STUN + TURN). Updated by IceConfigProvider.
  /// GENERAL lane only — the Share lane never reads this. Used only when
  /// [iceConfigFor] is unset.
  Map<String, dynamic> iceServers;

  /// The general lane's config for one peer, offer and answer side
  /// (`IceConfigNotifier.forPeer`): relay-only for anyone who is not a friend
  /// or one of our devices (HOL-SEC-237).
  Map<String, dynamic> Function(String peerId)? iceConfigFor;

  Map<String, dynamic> _generalConfigFor(String peerId) =>
      iceConfigFor?.call(peerId) ?? iceServers;

  /// Relay domain, for the STUN-only fallback config used when a Share offer
  /// arrives before we've been told this peer's Share config.
  final String relayDomain;

  final Map<String, _PeerConn> _connections = {};

  /// Active SHARE peer connections: peer_id -> _PeerConn. Deliberately a second
  /// connection to the same peer — see [_Lane].
  final Map<String, _PeerConn> _shareConnections = {};

  final Map<String, _IncomingTransfer> _transfers = {};

  /// Queued ICE candidates that arrived before the connection was created.
  final PendingRtcIce<RTCIceCandidate> _pendingIceCandidates = PendingRtcIce();

  /// Callback to request reconnection after a non-idle disconnect.
  void Function(String peerId)? onReconnectNeeded;

  /// Peers we're intentionally closing (idle timeout or manual).
  /// Prevents triggering reconnect for intentional disconnects.
  final Set<String> _intentionalClose = {};
  final Set<String> _shareIntentionalClose = {};

  /// Guards against concurrent connectToPeer calls for the same peer.
  final Set<String> _connecting = {};
  final Set<String> _shareConnecting = {};

  /// The conn id of each dial still building its connection, per peer.
  final Map<String, String> _dialing = {};
  final Map<String, String> _shareDialing = {};

  /// Peers whose offer we are answering; no dial of ours starts meanwhile.
  final Set<String> _answering = {};
  final Set<String> _shareAnswering = {};

  /// Dials that yielded to the peer's offer while still being built.
  final Set<String> _yieldedDials = {};

  /// Moves on every [rejudgeGeneralLegs]: a general leg whose config was read
  /// before a move is built again from the new verdict before it is used.
  int _legEpoch = 0;

  /// Rebuilds of one dial or answer across trust moves before it is left to
  /// the late re-judge; bounds a move that keeps landing mid-build.
  static const _maxLegRebuilds = 3;

  /// Timestamp of last keepalive ping sent per peer (for RTT measurement).
  final Map<String, DateTime> _pingSentAt = {};

  void Function(String transferId)? onSendComplete;

  /// Called when a receive completes (transferId, tempPath, senderPeerId, kind, shardIndex).
  void Function(String transferId, String tempPath, String senderPeerId,
      String kind, int shardIndex)? onReceiveComplete;

  /// Called when a screen audio packet is received from a peer.
  /// Payload is raw bytes: [seq:4][opus_data...].
  void Function(String peerId, Uint8List data)? onScreenAudioReceived;
  int _screenAudioMissCount = 0;

  // Screen-audio send backpressure. The 'hollow-data' channel is reliable and
  // ordered because file transfers need that, but screen audio streams about
  // 250 small packets a second: when it cannot drain fast enough the SCTP
  // send buffer climbs and libwebrtc CLOSES the channel at its 16MB cap.
  // Dropping a stale real-time packet is a tiny glitch; a multi-MB backlog is
  // seconds of latency followed by channel death.
  static const int _kScreenAudioMaxBufferedBytes = 256 * 1024; // 256 KB
  int _screenAudioSent = 0;
  int _screenAudioDropped = 0;
  // Desktop native flutter_webrtc does NOT push bufferedAmount-change events,
  // so the cached getter stays 0 forever and the real value has to be polled.
  // Polling per packet would flood the method channel, hence a cached reading
  // per peer refreshed at most once per _kBufferPollEveryNSends sends.
  final Map<String, int> _screenAudioBufferedCache = {};
  final Set<String> _screenAudioBufferPolling = {};
  int _screenAudioSendTick = 0;
  static const int _kBufferPollEveryNSends = 12;

  /// Called when a STUN-only (Share) connection fails — peer unreachable without TURN.
  void Function(String peerId)? onShareConnectionFailed;

  /// STUN-only ICE config remembered per Share peer, so an offer we ANSWER is
  /// built from the Share config too.
  ///
  /// Entries deliberately OUTLIVE the connection: a dropped link is re-offered
  /// by the remote within a tick, and forgetting on cleanup would leave the
  /// answer path guessing.
  final Map<String, Map<String, dynamic>> _shareIceConfig = {};

  /// Builds a peer connection from an ICE config; tests stand in for libwebrtc.
  final Future<RTCPeerConnection> Function(Map<String, dynamic> config)
      _newPeerConnection;

  /// How long a `failed` before this link's first connect is held, waiting
  /// for a late candidate, before it counts as a setup failure.
  @visibleForTesting
  Duration setupFailureGrace = kSetupFailureGrace;

  WebRtcService({
    required this.localPeerId,
    Map<String, dynamic>? iceServers,
    this.relayDomain = 'relay.anonlisten.com',
    String Function(String peerId)? resolveIdentity,
    Future<RTCPeerConnection> Function(Map<String, dynamic> config)?
        newPeerConnection,
  })  : iceServers = iceServers ?? _defaultIceServers(domain: relayDomain),
        resolveIdentity = resolveIdentity ?? ((p) => p),
        _newPeerConnection = newPeerConnection ?? createPeerConnection;

  Map<String, _PeerConn> _connsFor(_Lane lane) =>
      lane == _Lane.share ? _shareConnections : _connections;

  Set<String> _connectingFor(_Lane lane) =>
      lane == _Lane.share ? _shareConnecting : _connecting;

  Set<String> _intentionalFor(_Lane lane) =>
      lane == _Lane.share ? _shareIntentionalClose : _intentionalClose;

  Map<String, String> _dialingFor(_Lane lane) =>
      lane == _Lane.share ? _shareDialing : _dialing;

  Set<String> _answeringFor(_Lane lane) =>
      lane == _Lane.share ? _shareAnswering : _answering;

  /// Whether we give way when our dial and [peerId]'s offer cross. The lower
  /// MASTER identity yields: the two ends must reach opposite answers, and a
  /// multi-device peer shows each side a different device id.
  bool _yieldsTo(String peerId) =>
      resolveIdentity(localPeerId).compareTo(resolveIdentity(peerId)) < 0;

  /// Whether [conn] is still the connection stored for its peer: events from a
  /// superseded one must not touch the live one under the same key.
  bool _isCurrent(_PeerConn conn) => _connsFor(conn.lane)[conn.peerId] == conn;

  String _sigOffer(_Lane lane) =>
      lane == _Lane.share ? _kSigShareOffer : _kSigOffer;
  String _sigAnswer(_Lane lane) =>
      lane == _Lane.share ? _kSigShareAnswer : _kSigAnswer;
  String _sigIce(_Lane lane) => lane == _Lane.share ? _kSigShareIce : _kSigIce;

  String _tag(_Lane lane) => lane == _Lane.share ? 'share' : 'general';

  /// ICE config for a Share connection to [peerId]. Never the general config;
  /// falls back to plain STUN-only when the Share tick has not handed us one
  /// yet, since an offer can land before our own tick fires.
  Map<String, dynamic> _shareConfigFor(String peerId) =>
      _shareIceConfig[peerId] ?? _defaultIceServers(domain: relayDomain);

  /// Finds the live, OPEN connection to [peerId], resolving device to master.
  /// `_connections` is DEVICE-keyed (the routable socket) while callers from
  /// the call and screen-share layers pass the MASTER id, so a direct lookup
  /// misses the call's real channel: sends to the master are silently dropped
  /// and a doomed second connect to the bare master times out. See
  /// feedback_webrtc_datachannel_multidevice.
  _PeerConn? _openConnForIdentity(String peerId, [_Lane lane = _Lane.general]) {
    final map = _connsFor(lane);
    final direct = map[peerId];
    if (direct?.dataChannel?.state == RTCDataChannelState.RTCDataChannelOpen) {
      return direct;
    }
    final wantId = resolveIdentity(peerId);
    for (final conn in map.values) {
      if (conn.dataChannel?.state != RTCDataChannelState.RTCDataChannelOpen) {
        continue;
      }
      if (resolveIdentity(conn.peerId) == wantId) return conn;
    }
    return null;
  }

  /// The open channel to exactly the device [peerId], never a sibling's.
  _PeerConn? _openConnForDevice(String peerId, [_Lane lane = _Lane.general]) {
    final conn = _connsFor(lane)[peerId];
    return conn?.dataChannel?.state == RTCDataChannelState.RTCDataChannelOpen
        ? conn
        : null;
  }

  /// Check if a peer has an active GENERAL data channel (device<->master aware).
  bool hasPeerChannel(String peerId) {
    return _openConnForIdentity(peerId) != null;
  }

  /// Check if a peer has an active SHARE data channel.
  bool hasShareChannel(String peerId) {
    return _openConnForIdentity(peerId, _Lane.share) != null;
  }

  /// Send a screen audio packet to a peer over the existing data channel.
  /// Format: [0x03][payload...]. Payload is [seq:4][opus_data...].
  void sendScreenAudio(String peerId, Uint8List payload) {
    // Resolve to the call's actual device-keyed channel: the caller passes
    // the MASTER id, which is not a key in _connections, and without this
    // every audio packet is silently dropped.
    var conn = _openConnForIdentity(peerId);
    // Last resort: with resolution cold and exactly ONE open data channel, it
    // is the call peer. Screen audio only, and only when that channel's owner
    // is UNKNOWN to the link map: a resolvable owner that did not match is a
    // DIFFERENT person, and routing this viewer's audio there would double it.
    if (conn == null) {
      final open = _connections.values
          .where((c) =>
              c.dataChannel?.state == RTCDataChannelState.RTCDataChannelOpen)
          .toList();
      if (open.length == 1 &&
          resolveIdentity(open.first.peerId) == open.first.peerId) {
        conn = open.first;
        if (_screenAudioSent == 0 && _screenAudioDropped == 0) {
          _log('[HOLLOW-WEBRTC-DART] screen-audio: id $peerId unresolved, '
              'using the single open channel ${conn.peerId}');
        }
      }
    }
    final dc = conn?.dataChannel;
    if (conn == null || dc == null ||
        dc.state != RTCDataChannelState.RTCDataChannelOpen) {
      return;
    }
    final connKey = conn.peerId; // device id — the real connection/cache key

    // Backpressure: DROP this packet rather than queue it. Queuing real-time
    // audio adds latency and, once the buffer hits libwebrtc's 16MB cap, the
    // channel is force-closed.
    _maybeRefreshScreenAudioBuffer(connKey, dc);
    final buffered = _screenAudioBufferedCache[connKey] ?? 0;
    if (buffered > _kScreenAudioMaxBufferedBytes) {
      _screenAudioDropped++;
      if (_screenAudioDropped <= 5 || _screenAudioDropped % 250 == 0) {
        _log('[HOLLOW-WEBRTC-DART] screen-audio backpressure: dropped '
            '$_screenAudioDropped (buffered=${buffered}B sent=$_screenAudioSent)');
      }
      return;
    }

    final packet = Uint8List(1 + payload.length);
    packet[0] = _kTypeScreenAudio;
    packet.setRange(1, packet.length, payload);
    try {
      dc.send(RTCDataChannelMessage.fromBinary(packet));
      _screenAudioSent++;
    } catch (e) {
      // A failed send (e.g. transient buffer-full) must NOT kill the stream.
      _screenAudioDropped++;
      if (_screenAudioDropped <= 5) {
        _log('[HOLLOW-WEBRTC-DART] screen-audio send failed (dropped): $e');
      }
    }
  }

  /// Refreshes the cached SCTP buffered-bytes for [peerId] at most once every
  /// _kBufferPollEveryNSends sends, since desktop native has no push event.
  /// Fire-and-forget; the cache is read synchronously by the next send, one
  /// poll in flight per peer.
  void _maybeRefreshScreenAudioBuffer(String peerId, RTCDataChannel dc) {
    _screenAudioSendTick++;
    if (_screenAudioSendTick % _kBufferPollEveryNSends != 0) return;
    if (!_screenAudioBufferPolling.add(peerId)) return; // already polling
    dc.getBufferedAmount().then((amount) {
      _screenAudioBufferedCache[peerId] = amount;
    }).catchError((_) {
      // Getter failed (channel gone) — clear so we don't wedge on a stale value.
      _screenAudioBufferedCache.remove(peerId);
    }).whenComplete(() {
      _screenAudioBufferPolling.remove(peerId);
    });
  }

  /// Remember that [peerId] is a Share peer and which STUN-only config it uses,
  /// so the answer path can reuse it. Safe to call repeatedly.
  void noteShareIceConfig(String peerId, Map<String, dynamic> config) {
    _shareIceConfig[peerId] = config;
  }

  /// Initiate the GENERAL WebRTC connection to a peer (offerer side).
  Future<void> connectToPeer(String peerId) async {
    if (_connections.containsKey(peerId)) return;
    // Already an OPEN channel to this person under a device id: do not open a
    // doomed second connection to the bare master, which has no routable
    // socket and times out. Reuse the existing channel.
    if (_openConnForIdentity(peerId) != null) return;
    // Cold device-link map: identity did not resolve, but a single open
    // channel is PROBABLY this call peer. Only take the shortcut when that
    // channel's owner is UNKNOWN to the map too: "cold map" and "a different
    // second person" look the same to the resolver, and blindly reusing
    // silently skipped dialing a genuine second peer, so a late-joining VC
    // viewer lost its data channel and gossip lost a neighbor.
    final open = _connections.values
        .where(
            (c) => c.dataChannel?.state == RTCDataChannelState.RTCDataChannelOpen)
        .toList();
    if (open.length == 1 &&
        resolveIdentity(open.first.peerId) == open.first.peerId) {
      _log('[HOLLOW-WEBRTC-DART] connectToPeer($peerId): unresolved but one '
          'open channel exists (owner unknown to link map) — reusing, not '
          'dialing master');
      return;
    }
    await _dial(peerId, _Lane.general, _generalConfigFor(peerId));
  }

  /// Initiates the dedicated STUN-only SHARE connection (offerer side).
  ///
  /// NEVER reuses the general connection, however healthy: that reuse is
  /// exactly the hole this lane closes, pushing multi-GB payloads through the
  /// relay for anyone you already chat with (HOLLOW_PLAN §7A forbids it).
  Future<void> connectShareToPeer(
      String peerId, Map<String, dynamic> config) async {
    // Record the Share config BEFORE any early return: we may not end up
    // dialling, but the answer path still needs this peer's STUN-only config.
    noteShareIceConfig(peerId, config);
    if (_shareConnections.containsKey(peerId)) return;
    if (_openConnForIdentity(peerId, _Lane.share) != null) return;
    await _dial(peerId, _Lane.share, config);
  }

  /// Create the peer connection + data channel and send the offer, on [lane].
  Future<void> _dial(String peerId, _Lane lane, Map<String, dynamic> config,
      {int rebuilt = 0}) async {
    final conns = _connsFor(lane);
    // The peer's offer is being answered: that connection is the one to keep.
    if (_answeringFor(lane).contains(peerId)) return;
    if (!_connectingFor(lane).add(peerId)) return;

    final isShare = lane == _Lane.share;
    final connId = _generateConnId();
    final epoch = _legEpoch;
    var handedOver = false;
    _dialingFor(lane)[peerId] = connId;
    _log('[HOLLOW-WEBRTC-DART] Connecting to $peerId '
        '(lane=${_tag(lane)}, conn=$connId, local=$localPeerId, '
        'relayOnly=${isRelayOnlyConfig(config)})');

    try {
      final RTCPeerConnection pc;
      try {
        pc = await _newPeerConnection(config);
      } finally {
        if (_dialingFor(lane)[peerId] == connId) _dialingFor(lane).remove(peerId);
      }
      // We gave way to the peer's offer while this was being built.
      if (_yieldedDials.remove(connId)) {
        _connectingFor(lane).remove(peerId);
        _log('[HOLLOW-WEBRTC-DART] Dropping our dial to $peerId '
            '(lane=${_tag(lane)}, conn=$connId): the peer\'s offer is answered');
        await _closeConn(_PeerConn(
            pc: pc, connId: connId, peerId: peerId, isOfferer: true, lane: lane));
        return;
      }
      // Who we trust moved while it was built: nothing has used it yet, so the
      // dial starts over from the new verdict.
      if (!isShare && epoch != _legEpoch && rebuilt < _maxLegRebuilds) {
        handedOver = true;
        _connectingFor(lane).remove(peerId);
        _log('[HOLLOW-WEBRTC-DART] Leg policy for $peerId moved while dialling '
            '(conn=$connId), building it again');
        await _closeConn(_PeerConn(
            pc: pc, connId: connId, peerId: peerId, isOfferer: true, lane: lane));
        await _dial(peerId, lane, _generalConfigFor(peerId),
            rebuilt: rebuilt + 1);
        return;
      }
      final conn = _PeerConn(
        pc: pc,
        connId: connId,
        peerId: peerId,
        isOfferer: true,
        lane: lane,
        relayOnly: isRelayOnlyConfig(config),
      );
      conns[peerId] = conn;
      _connectingFor(lane).remove(peerId);

      final dcInit = RTCDataChannelInit()
        ..ordered = true;
      final dc = await pc.createDataChannel(
          isShare ? 'hollow-share' : 'hollow-data', dcInit);
      conn.dataChannel = dc;
      _setupDataChannel(dc, conn);

      pc.onIceCandidate = (candidate) {
        if (candidate.candidate == null || candidate.candidate!.isEmpty) return;
        // Belt and braces on the Share lane: we configure no TURN server, so a
        // relay candidate should be impossible — never ship one if it is.
        if (isShare && _isRelayCandidate(candidate.candidate!)) {
          _log('[HOLLOW-WEBRTC-DART] Share: dropping our own relay candidate '
              'for $peerId (should be unreachable — STUN-only config)');
          return;
        }
        final leaving =
            candidateForLeg(candidate.candidate!, relayOnly: conn.relayOnly);
        if (leaving == null) return;
        final payload = jsonEncode({
          'candidate': leaving,
          'sdpMid': candidate.sdpMid,
          'sdpMLineIndex': candidate.sdpMLineIndex,
        });
        network_api.webrtcSendSignal(
          peerId: peerId,
          signalType: _sigIce(lane),
          payload: payload,
          connId: conn.connId, // Use current connId (may change on glare)
        );
      };

      pc.onConnectionState = (state) {
        _handleConnectionState(conn, state);
      };

      final offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      // We gave way to the peer's offer meanwhile; ours would only be ignored.
      if (!_isCurrent(conn)) return;

      // Raw SDP string, not JSON-wrapped: Rust puts it directly in
      // HavenMessage::RtcOffer.sdp / RtcShareOffer.sdp.
      await network_api.webrtcSendSignal(
        peerId: peerId,
        signalType: _sigOffer(lane),
        payload: _outgoingSdp(offer.sdp!, conn),
        connId: connId,
      );

      // If the data channel doesn't open within 10s, tear down the stale
      // connection so incoming offers or fresh attempts aren't blocked.
      Future.delayed(const Duration(seconds: 10), () {
        final current = conns[peerId];
        final opened = isShare ? hasShareChannel(peerId) : hasPeerChannel(peerId);
        if (current != null && current.connId == connId && !opened) {
          _log('[HOLLOW-WEBRTC-DART] Connection timeout for $peerId '
              '(lane=${_tag(lane)}, conn=$connId) — no data channel opened');
          _cleanupConnection(peerId, lane);
          _notifyDisconnected(peerId, lane);
        }
      });
    } catch (e) {
      _connectingFor(lane).remove(peerId);
      _log('[HOLLOW-WEBRTC-DART] connectToPeer failed for $peerId '
          '(lane=${_tag(lane)}): $e');
      // A throw after the PC was created and stored leaves a live PC and its
      // thread-set in the map. Dispose it, but only if it is still OUR
      // connId: a glare supersede may already have replaced the entry.
      final partial = conns[peerId];
      if (partial != null && partial.connId == connId) {
        await _cleanupConnection(peerId, lane);
      }
    } finally {
      // A move after it was stored: the re-judge rebuilds it, a throw or not.
      if (!isShare && !handedOver && epoch != _legEpoch) {
        unawaited(rejudgeGeneralLegs());
      }
    }
  }

  /// True for an ICE candidate line that routes through a TURN server.
  static bool _isRelayCandidate(String candidate) =>
      candidate.contains(' typ relay');

  /// Our SDP as it may leave on [conn]: Share drops relay lines, a relay-only
  /// leg drops everything else.
  static String _outgoingSdp(String sdp, _PeerConn conn) {
    final shareSafe = _stripRelayCandidates(sdp, conn.lane);
    return conn.relayOnly ? scrubSdpForRelayOnly(shareSafe) : shareSafe;
  }

  /// Strips any `typ relay` candidate line from an SDP on the Share lane.
  ///
  /// Ours cannot contain them, but a modified or future client's could, and
  /// libwebrtc would happily use a REMOTE relay candidate even though we
  /// gathered none. Stripping makes "Share never touches the relay" something
  /// we enforce rather than trust the peer for.
  static String _stripRelayCandidates(String sdp, _Lane lane) {
    if (lane != _Lane.share || !sdp.contains(' typ relay')) return sdp;
    final kept = sdp
        .split('\n')
        .where((line) => !(line.startsWith('a=candidate:') &&
            _isRelayCandidate(line)))
        .toList();
    _log('[HOLLOW-WEBRTC-DART] Share: stripped relay candidates from SDP');
    return kept.join('\n');
  }

  /// Handle an incoming signaling message from Rust.
  Future<void> handleSignal(
    String peerId,
    String signalType,
    String payload,
    String connId,
  ) async {
    try {
      switch (signalType) {
        case _kSigOffer:
          await _handleOffer(peerId, payload, connId, _Lane.general);
        case _kSigAnswer:
          await _handleAnswer(peerId, payload, connId, _Lane.general);
        case _kSigIce:
          await _handleIce(peerId, payload, connId, _Lane.general);
        case _kSigShareOffer:
          await _handleOffer(peerId, payload, connId, _Lane.share);
        case _kSigShareAnswer:
          await _handleAnswer(peerId, payload, connId, _Lane.share);
        case _kSigShareIce:
          await _handleIce(peerId, payload, connId, _Lane.share);
      }
    } catch (e) {
      _log('[HOLLOW-WEBRTC-DART] Signal error ($signalType from $peerId): $e');
    }
  }

  /// Send a file over WebRTC data channel.
  Future<void> sendFile(
    String peerId,
    String transferId,
    String filePath,
    int totalSize,
    String kind,
    int shardIndex, {
    int chunkIndex = 0,
  }) async {
    // Share chunks ride the dedicated STUN-only lane and NEVER fall back to the
    // general (TURN-capable) channel — falling back is the whole bug.
    final lane = kind == 'share_chunk' ? _Lane.share : _Lane.general;
    final conn = rtcSendMayUseSibling(kind)
        ? _openConnForIdentity(peerId, lane)
        : _openConnForDevice(peerId, lane);
    if (conn == null) {
      _log('[HOLLOW-WEBRTC-DART] No ${_tag(lane)} data channel for $peerId, '
          'failing transfer $transferId');
      await _reportTransferFailed(
          transferId, peerId, lane, 'No active data channel');
      return;
    }

    _armIdleTimer(conn, lane);

    await conn.sendSlots.acquire();
    try {
      // Read entire file into memory (like WS path) to avoid per-chunk async
      // I/O. AtRest, not dart:io: a source under the data root is ciphertext,
      // and a user-picked one passes straight through.
      final fileData = await AtRest.read(filePath);
      final dc = conn.dataChannel!;

      final typeFlag = switch (kind) {
        'shard' => _kTypeShard,
        'share_chunk' => _kTypeShareChunk,
        _ => _kTypeFile,
      };
      final idPadded = _padId(transferId);

      // Header layout: [type:1][id:64][size:8][extra...][data], where extra
      // is a u16 LE shard index, a u32 LE share-chunk index, or nothing for
      // a plain file.
      final extraLen = switch (kind) {
        'shard' => 2,
        'share_chunk' => 4,
        _ => 0,
      };
      final headerLen = 1 + 64 + 8 + extraLen;
      final firstDataLen = min(_kChunkSize - headerLen, fileData.length);

      final firstChunk = BytesBuilder();
      firstChunk.addByte(typeFlag);
      firstChunk.add(idPadded);
      firstChunk.add(
          (ByteData(8)..setUint64(0, totalSize, Endian.little))
              .buffer
              .asUint8List());
      if (kind == 'shard') {
        firstChunk.add(
            (ByteData(2)..setUint16(0, shardIndex, Endian.little))
                .buffer
                .asUint8List());
      } else if (kind == 'share_chunk') {
        firstChunk.add(
            (ByteData(4)..setUint32(0, chunkIndex, Endian.little))
                .buffer
                .asUint8List());
      }
      firstChunk.add(Uint8List.sublistView(fileData, 0, firstDataLen));
      dc.send(RTCDataChannelMessage.fromBinary(firstChunk.takeBytes()));

      int offset = firstDataLen;

      // Chunks go at full speed; getBufferedAmount() backpressure pauses only
      // when the SCTP send buffer exceeds the threshold.
      while (offset < fileData.length) {
        final contDataLen = min(_kChunkSize - 65, fileData.length - offset);
        final chunk = BytesBuilder();
        chunk.addByte(_kTypeContinuation);
        chunk.add(idPadded);
        chunk.add(Uint8List.sublistView(fileData, offset, offset + contDataLen));
        dc.send(RTCDataChannelMessage.fromBinary(chunk.takeBytes()));

        offset += contDataLen;

        var buffered = await dc.getBufferedAmount();
        while (buffered > _kMaxBufferedAmount) {
          await Future.delayed(const Duration(milliseconds: 5));
          buffered = await dc.getBufferedAmount();
        }

        // Only the receiver emits progress; the file is already on disk here.
      }

      // dc.send() does not throw on a closing channel, it silently drops the
      // bytes, so verify the channel is still open.
      if (dc.state != RTCDataChannelState.RTCDataChannelOpen) {
        _log('[HOLLOW-WEBRTC-DART] Data channel died during send of $transferId — triggering WSS fallback');
        await _reportTransferFailed(
            transferId, peerId, lane, 'Data channel closed during send');
        return;
      }

      _armIdleTimer(conn, lane);
      _log('[HOLLOW-WEBRTC-DART] Send complete: $transferId ($offset bytes)');
      onSendComplete?.call(transferId);
      await network_api.webrtcSendComplete(transferId: transferId);
    } catch (e) {
      _log('[HOLLOW-WEBRTC-DART] Send failed: $transferId — $e');
      await _reportTransferFailed(transferId, peerId, lane, e.toString());
    } finally {
      conn.sendSlots.release();
    }
  }

  /// Reports a failed transfer to Rust on the right lane.
  ///
  /// The general lane's report also evicts the peer from Rust's `webrtc_peers`
  /// and drives the WSS relay retry; the Share lane has its OWN set and no
  /// relay retry, so crossing them takes one lane out of service over the
  /// other's hiccup.
  Future<void> _reportTransferFailed(
      String transferId, String peerId, _Lane lane, String error) async {
    if (lane == _Lane.share) {
      await network_api.webrtcShareTransferFailed(
        transferId: transferId,
        peerId: peerId,
        error: error,
      );
      return;
    }
    await network_api.webrtcTransferFailed(
      transferId: transferId,
      peerId: peerId,
      error: error,
    );
  }

  /// Sends a broadcast file to a peer via data channel (gossip relay tree),
  /// using type byte 0x02 with extra broadcast metadata in the header.
  Future<void> sendBroadcast(
    String peerId,
    String broadcastId,
    int ttl,
    String originPeerId,
    String filePath,
    int totalSize,
    String kind,
    int shardIndex,
  ) async {
    // The broadcast metadata (broadcastId, ttl, originPeerId) does not ride a
    // 0x02 header yet; the relay still works end-to-end because Rust already
    // knows the broadcast_id from the BroadcastMeta MLS envelope.
    final transferId = '${broadcastId}_$peerId';
    await sendFile(peerId, transferId, filePath, totalSize, kind, shardIndex);
  }

  /// Sends a small gossip frame (CRDT op JSON) to a peer: [0x04][payload].
  /// Best-effort by design: Rust only picks targets it believes are connected,
  /// and its relay fallback plus the sync backstop cover any miss. False when
  /// the channel is not open.
  bool sendGossipOp(String peerId, Uint8List payload) {
    final ch = _connections[peerId]?.dataChannel;
    if (ch == null || ch.state != RTCDataChannelState.RTCDataChannelOpen) {
      return false;
    }
    final frame = Uint8List(payload.length + 1);
    frame[0] = _kTypeGossipOp;
    frame.setRange(1, frame.length, payload);
    ch.send(RTCDataChannelMessage.fromBinary(frame));
    return true;
  }

  /// Close the GENERAL connection to a peer (intentional — no reconnect).
  Future<void> disconnectPeer(String peerId) async {
    _intentionalClose.add(peerId);
    await _cleanupConnection(peerId, _Lane.general);
  }

  /// Close the SHARE connection to a peer (intentional — no reconnect).
  Future<void> disconnectSharePeer(String peerId) async {
    _shareIntentionalClose.add(peerId);
    await _cleanupConnection(peerId, _Lane.share);
  }

  /// Rebuilds each GENERAL connection whose transport policy no longer fits
  /// its peer's config (HOL-SEC-237), and returns their peers. Call it when
  /// who we trust moved in Rust: a peer who became a friend gets a direct leg,
  /// and one who stopped being trusted loses the direct leg now, not at its
  /// next reconnect (its checks would keep reaching our host sockets).
  Future<List<String>> rejudgeGeneralLegs() async {
    _legEpoch++;
    final rebuilt = <String>[];
    for (final conn in _connections.values.toList()) {
      if (!_isCurrent(conn)) continue;
      final config = _generalConfigFor(conn.peerId);
      if (isRelayOnlyConfig(config) == conn.relayOnly) continue;
      final peerId = conn.peerId;
      _log('[HOLLOW-WEBRTC-DART] Leg policy for $peerId moved '
          '(relayOnly ${conn.relayOnly} -> ${isRelayOnlyConfig(config)}), '
          'rebuilding conn=${conn.connId}');
      rebuilt.add(peerId);
      // Ours, not a lost link: what rode the old channel fails and Rust hears.
      _intentionalClose.add(peerId);
      await _onDataChannelClosed(peerId, _Lane.general);
      await _dial(peerId, _Lane.general, _generalConfigFor(peerId));
    }
    return rebuilt;
  }

  /// Remove and close a peer connection without marking intentional.
  Future<void> _cleanupConnection(String peerId,
      [_Lane lane = _Lane.general]) async {
    _connectingFor(lane).remove(peerId);
    final conn = _connsFor(lane).remove(peerId);
    if (conn != null) await _closeConn(conn);
  }

  /// Tells Rust a lane's data channel is gone. The two sets are separate: the
  /// general one gates file, shard and gossip routing, the Share one gates
  /// chunk scheduling and serving.
  void _notifyDisconnected(String peerId, _Lane lane) {
    if (lane == _Lane.share) {
      network_api.webrtcSharePeerDisconnected(peerId: peerId)
          .catchError((_) {});
      return;
    }
    network_api.webrtcPeerDisconnected(peerId: peerId).catchError((_) {});
  }

  /// Closes one connection's timers, channel and PC WITHOUT touching the
  /// _connections map, since the caller owns that entry (superseding an
  /// orphaned connection being replaced for the same peer).
  Future<void> _closeConn(_PeerConn conn) async {
    conn.setupFailure?.cancel();
    conn.idleTimer?.cancel();
    conn.keepaliveTimer?.cancel();
    try {
      await conn.dataChannel?.close();
    } catch (_) {}
    // close() and dispose() get SEPARATE guards: if close() throws on an
    // already-failing native PC, dispose() (which frees the thread-set) must
    // still run, or the libwebrtc threads leak.
    try {
      await conn.pc.close();
    } catch (_) {}
    try {
      await conn.pc.dispose();
    } catch (_) {}
  }

  Future<void> dispose() async {
    final peers = _connections.keys.toList();
    for (final peerId in peers) {
      await disconnectPeer(peerId);
    }
    final sharePeers = _shareConnections.keys.toList();
    for (final peerId in sharePeers) {
      await disconnectSharePeer(peerId);
    }
    // Close any in-flight incoming transfers' IOSinks + delete their temp files
    // before dropping them — clearing the map alone leaks open file handles.
    for (final transfer in _transfers.values) {
      try {
        await transfer.sink.close();
      } catch (_) {}
      try {
        File(transfer.tempPath).deleteSync();
      } catch (_) {}
    }
    _transfers.clear();
    _pendingIceCandidates.clear(); // Phase 6.25 leak fix
    _connecting.clear();
    _shareConnecting.clear();
    _dialing.clear();
    _shareDialing.clear();
    _answering.clear();
    _shareAnswering.clear();
    _yieldedDials.clear();
    _intentionalClose.clear();
    _shareIntentionalClose.clear();
    _shareIceConfig.clear();
    _pingSentAt.clear();
    _screenAudioBufferedCache.clear();
    _screenAudioBufferPolling.clear();
  }

  Future<void> _handleOffer(
      String peerId, String payload, String connId, _Lane lane) async {
    // payload is the raw SDP string (not JSON). On the Share lane, drop any
    // relay candidates the remote inlined before libwebrtc ever sees them.
    final sdp = _stripRelayCandidates(payload, lane);
    final conns = _connsFor(lane);

    // Glare tiebreaker: compare MASTER identities, not raw peer ids. The
    // relay reports DEVICE ids and a multi-device peer can surface as
    // different ids on each side, so a raw compare is NOT antisymmetric
    // across the two machines: both compute "impolite", neither answers, and
    // the data channel never opens.
    final bool politeSelf = _yieldsTo(peerId);

    // Our own dial to this peer is still building its connection: the same
    // rule as a stored one, or both connections end up under one key.
    final dialing = _dialingFor(lane)[peerId];
    if (dialing != null) {
      if (!politeSelf) {
        _log('[HOLLOW-WEBRTC-DART] Glare (${_tag(lane)}): we are impolite, '
            'ignoring offer from $peerId while our dial is built');
        return;
      }
      _log('[HOLLOW-WEBRTC-DART] Glare (${_tag(lane)}): we are polite, '
          'giving up our dial to $peerId while it is built');
      _yieldedDials.add(dialing);
    }

    final existing = conns[peerId];
    if (existing != null) {
      // Same connId = renegotiation on existing connection (media track change).
      if (existing.connId == connId) {
        _log('[HOLLOW-WEBRTC-DART] Renegotiation offer from $peerId '
            '(lane=${_tag(lane)}, conn=$connId)');

        // Renegotiation glare: if we also sent an offer, the polite peer
        // rolls back.
        final signalingState = existing.pc.signalingState;
        if (signalingState == RTCSignalingState.RTCSignalingStateHaveLocalOffer) {
          if (politeSelf) {
            _log('[HOLLOW-WEBRTC-DART] Renegotiation glare: rolling back');
            await existing.pc.setLocalDescription(
                RTCSessionDescription(null, 'rollback'));
          } else {
            _log('[HOLLOW-WEBRTC-DART] Renegotiation glare: ignoring theirs');
            return;
          }
        }

        await existing.pc.setRemoteDescription(
            RTCSessionDescription(sdp, 'offer'));

        final answer = await existing.pc.createAnswer();
        await existing.pc.setLocalDescription(answer);

        await network_api.webrtcSendSignal(
          peerId: peerId,
          signalType: _sigAnswer(lane),
          payload: _outgoingSdp(answer.sdp!, existing),
          connId: connId,
        );
        _log('[HOLLOW-WEBRTC-DART] Sent renegotiation answer to $peerId');
        return;
      }

      // Different connId = glare on the initial connection. Resolved WITHIN
      // the lane: a Share offer must never tear down the general connection,
      // and they are independent transports.
      if (!politeSelf) {
        _log('[HOLLOW-WEBRTC-DART] Glare (${_tag(lane)}): we are impolite, '
            'ignoring offer from $peerId');
        return;
      }
    }

    // From here this offer's connection is the one we keep; a dial of ours
    // that starts meanwhile stands down.
    _answeringFor(lane).add(peerId);
    try {
      await _answerOffer(peerId, sdp, connId, lane, existing);
    } finally {
      _answeringFor(lane).remove(peerId);
    }
  }

  Future<void> _answerOffer(String peerId, String sdp, String connId,
      _Lane lane, _PeerConn? existing) async {
    final conns = _connsFor(lane);
    if (existing != null) {
      _log('[HOLLOW-WEBRTC-DART] Glare (${_tag(lane)}): we are polite, '
          'dropping our connection to $peerId');
      // Its close event will be ignored as superseded, so an open channel is
      // closed out here: its unfinished transfers fail and Rust hears of it.
      if (existing.dataChannel?.state == RTCDataChannelState.RTCDataChannelOpen) {
        await _onDataChannelClosed(peerId, lane);
      } else {
        await _cleanupConnection(peerId, lane);
      }
    }

    _log('[HOLLOW-WEBRTC-DART] Handling offer from $peerId '
        '(lane=${_tag(lane)}, conn=$connId)');

    // Close any prior connection for this peer before replacing it in the
    // map, or the old PC's data channel stays open and orphaned, still
    // delivering packets: duplicate audio and a leaked channel.
    final prior = conns.remove(peerId);
    if (prior != null) {
      _log('[HOLLOW-WEBRTC-DART] Replacing prior ${_tag(lane)} connection to '
          '$peerId (closing orphan)');
      // AWAIT, or the orphan's close()/dispose() races the new PC's
      // construction, leaking the old thread-set and risking heap corruption
      // on Linux when a native teardown overlaps new-PC setup.
      await _closeConn(prior);
    }

    // A Share offer is ALWAYS answered from the STUN-only Share config: a
    // Share SEEDER mostly answers rather than dials, and the general config
    // would gather TURN and push every uploaded byte through the relay.
    var answerConfig =
        lane == _Lane.share ? _shareConfigFor(peerId) : _generalConfigFor(peerId);
    var epoch = _legEpoch;

    var pc = await _newPeerConnection(answerConfig);
    // Who we trust moved while it was built: before any remote description or
    // queued candidate reaches it, answer from the new verdict instead.
    for (var tries = 0;
        lane == _Lane.general && epoch != _legEpoch && tries < _maxLegRebuilds;
        tries++) {
      _log('[HOLLOW-WEBRTC-DART] Leg policy for $peerId moved while answering '
          '(conn=$connId), building it again');
      await _closeConn(_PeerConn(
          pc: pc, connId: connId, peerId: peerId, isOfferer: false, lane: lane));
      answerConfig = _generalConfigFor(peerId);
      epoch = _legEpoch;
      pc = await _newPeerConnection(answerConfig);
    }
    final conn = _PeerConn(
      pc: pc,
      connId: connId, // Use THEIR connId — answers must match
      peerId: peerId,
      isOfferer: false,
      lane: lane,
      relayOnly: isRelayOnlyConfig(answerConfig),
    );
    conns[peerId] = conn;

    // The answerer receives the data channel via onDataChannel; do NOT call
    // _onDataChannelReady here, since _setupDataChannel fires it on open and
    // both would double-fire webrtcPeerConnected and start two keepalives.
    pc.onDataChannel = (dc) {
      _log('[HOLLOW-WEBRTC-DART] onDataChannel fired for $peerId '
          '(lane=${_tag(lane)}, label=${dc.label})');
      conn.dataChannel = dc;
      _setupDataChannel(dc, conn);
    };

    pc.onIceCandidate = (candidate) {
      if (candidate.candidate == null || candidate.candidate!.isEmpty) return;
      if (lane == _Lane.share && _isRelayCandidate(candidate.candidate!)) {
        _log('[HOLLOW-WEBRTC-DART] Share: dropping our own relay candidate '
            'for $peerId (should be unreachable — STUN-only config)');
        return;
      }
      final leaving =
          candidateForLeg(candidate.candidate!, relayOnly: conn.relayOnly);
      if (leaving == null) return;
      final icePayload = jsonEncode({
        'candidate': leaving,
        'sdpMid': candidate.sdpMid,
        'sdpMLineIndex': candidate.sdpMLineIndex,
      });
      network_api.webrtcSendSignal(
        peerId: peerId,
        signalType: _sigIce(lane),
        payload: icePayload,
        connId: connId,
      );
    };

    pc.onConnectionState = (state) {
      _handleConnectionState(conn, state);
    };

    try {
      await pc.setRemoteDescription(RTCSessionDescription(sdp, 'offer'));

      final answer = await pc.createAnswer();
      await pc.setLocalDescription(answer);

      await network_api.webrtcSendSignal(
        peerId: peerId,
        signalType: _sigAnswer(lane),
        payload: _outgoingSdp(answer.sdp!, conn),
        connId: connId,
      );
      _log('[HOLLOW-WEBRTC-DART] Sent answer to $peerId '
          '(lane=${_tag(lane)}, conn=$connId, relayOnly=${conn.relayOnly})');

      // Flush any ICE candidates that arrived before the offer was processed.
      await _flushPendingIce(peerId, connId, lane);
    } finally {
      // A move after it was stored: the re-judge rebuilds it, a throw or not.
      if (lane == _Lane.general && epoch != _legEpoch) {
        unawaited(rejudgeGeneralLegs());
      }
    }
  }

  Future<void> _handleAnswer(
      String peerId, String payload, String connId, _Lane lane) async {
    // A DM call dials a MASTER and the device that answers is another id, so
    // pairing falls back from the peer_id to conn_id within that identity.
    // Searched within the LANE, since each lane holds a connection per peer.
    final conn = _pairSignal(peerId, connId, lane);
    if (conn == null) {
      _log('[HOLLOW-WEBRTC-DART] Answer from $peerId matches no '
          '${_tag(lane)} offer of ours (conn=$connId)');
      return;
    }

    _log('[HOLLOW-WEBRTC-DART] Handling answer from $peerId (lane=${_tag(lane)}, conn=$connId, key=${conn.peerId})');

    await conn.pc.setRemoteDescription(
        RTCSessionDescription(_stripRelayCandidates(payload, lane), 'answer'));
  }

  _PeerConn? _pairSignal(String peerId, String connId, _Lane lane) =>
      pairRtcSignal(_connsFor(lane), peerId, connId, resolveIdentity);

  Future<void> _handleIce(
      String peerId, String payload, String connId, _Lane lane) async {
    final json = jsonDecode(payload);
    final candidateStr = json['candidate'] as String;
    // The Share lane is STUN-only on OUR side, but a relay candidate from the
    // REMOTE is still usable by libwebrtc, which would put Share bytes back
    // on the relay. Refuse them: enforcement beats trusting the peer.
    if (lane == _Lane.share && _isRelayCandidate(candidateStr)) {
      _log('[HOLLOW-WEBRTC-DART] Share: refused a relay ICE candidate from '
          '$peerId (conn=$connId) — Share stays STUN-only');
      return;
    }
    final candidate = RTCIceCandidate(
      candidateStr,
      json['sdpMid'] as String?,
      json['sdpMLineIndex'] as int?,
    );

    final conn = _pairSignal(peerId, connId, lane);
    if (conn == null) {
      _pendingIceCandidates.add(resolveIdentity(peerId), connId, candidate);
      _log('[HOLLOW-WEBRTC-DART] Queued ICE candidate for $peerId (conn=$connId, no connection yet)');
      return;
    }

    await conn.pc.addCandidate(candidate);
  }

  /// Flushes the ICE candidates [offerer]'s identity queued for [connId]
  /// before our answering connection existed.
  Future<void> _flushPendingIce(
      String offerer, String connId, _Lane lane) async {
    final queued = _pendingIceCandidates.take(resolveIdentity(offerer), connId);
    if (queued.isEmpty) return;
    final conn = _pairSignal(offerer, connId, lane);
    if (conn == null) return;
    _log('[HOLLOW-WEBRTC-DART] Flushing ${queued.length} queued ICE candidates for conn=$connId');
    for (final candidate in queued) {
      await conn.pc.addCandidate(candidate);
    }
  }

  void _setupDataChannel(RTCDataChannel dc, _PeerConn conn) {
    final peerId = conn.peerId;
    final lane = conn.lane;
    dc.onDataChannelState = (state) {
      _log('[HOLLOW-WEBRTC-DART] Data channel state: $peerId '
          '(${_tag(lane)}) -> $state');
      if (!_isCurrent(conn)) {
        _log('[HOLLOW-WEBRTC-DART] Ignoring a superseded ${_tag(lane)} '
            'connection to $peerId (conn=${conn.connId})');
        return;
      }
      if (state == RTCDataChannelState.RTCDataChannelOpen) {
        _onDataChannelReady(peerId, lane);
      } else if (state == RTCDataChannelState.RTCDataChannelClosed) {
        // Only react to final Closed state, not Closing (prevents double-fire).
        _onDataChannelClosed(peerId, lane);
      }
    };

    dc.onMessage = (msg) {
      _onDataChannelMessage(peerId, msg.binary, lane);
      _resetIdleTimer(peerId, lane);
    };
  }

  void _onDataChannelReady(String peerId, _Lane lane) {
    final conn = _connsFor(lane)[peerId];
    // Idempotency guard: _onDataChannelReady can fire more than once for the
    // same live channel (the answerer's onDataChannel plus onDataChannelState,
    // and reconnect churn), which would double-start the keepalive and
    // re-notify Rust.
    if (conn != null && conn.keepaliveTimer != null) return;

    _log('[HOLLOW-WEBRTC-DART] Data channel OPEN with $peerId '
        '(lane=${_tag(lane)})');
    _resetIdleTimer(peerId, lane);

    // Keepalive ping to prevent the idle timeout. The Share lane keeps it
    // too: while a share is in the registry the tick would re-dial an
    // idled-out link within seconds, so lapsing buys only signalling churn.
    if (conn != null) {
      conn.keepaliveTimer?.cancel();
      conn.keepaliveTimer = Timer.periodic(_kKeepaliveInterval, (_) {
        if (conn.dataChannel?.state == RTCDataChannelState.RTCDataChannelOpen) {
          _pingSentAt[_pingKey(peerId, lane)] = DateTime.now();
          conn.dataChannel!.send(
              RTCDataChannelMessage.fromBinary(Uint8List.fromList([_kTypePing])));
        }
      });
    }

    if (lane == _Lane.share) {
      network_api.webrtcSharePeerConnected(peerId: peerId).catchError((_) {});
      return;
    }
    network_api.webrtcPeerConnected(peerId: peerId);
  }

  /// RTT bookkeeping key — lane-scoped, or a Share pong would pop the general
  /// lane's timestamp and feed the gossip scorer a bogus round trip.
  String _pingKey(String peerId, _Lane lane) =>
      lane == _Lane.share ? '$peerId#share' : peerId;

  Future<void> _onDataChannelClosed(String peerId, _Lane lane) async {
    _log('[HOLLOW-WEBRTC-DART] Data channel CLOSED with $peerId '
        '(lane=${_tag(lane)})');
    final wasIntentional = _intentionalFor(lane).remove(peerId);
    _pingSentAt.remove(_pingKey(peerId, lane));
    _connectingFor(lane).remove(peerId);
    if (lane == _Lane.general) {
      _screenAudioBufferedCache.remove(peerId);
      _screenAudioBufferPolling.remove(peerId);
    }
    // Route through _closeConn so the PC is actually close()+dispose()'d and
    // BOTH timers are cancelled. Cancelling only idleTimer orphaned the PC
    // and left the keepalive Timer firing forever, on the highest-frequency
    // path there is. The map entry goes first, so a re-entrant callback from
    // dataChannel.close() finds no entry and short-circuits.
    final conn = _connsFor(lane).remove(peerId);
    if (conn != null) {
      await _closeConn(conn);
    }

    // Fail in-progress incoming transfers from this peer ON THIS LANE: Share
    // chunks ride the Share channel and everything else the general one, so
    // a close on one lane must not cancel the other's transfers.
    final incompleteIds = _transfers.entries
        .where((e) =>
            e.value.senderPeerId == peerId && _laneForKind(e.value.kind) == lane)
        .map((e) => e.key)
        .toList();
    for (final id in incompleteIds) {
      final transfer = _transfers.remove(id);
      if (transfer != null) {
        _log('[HOLLOW-WEBRTC-DART] Incomplete transfer $id from $peerId (${transfer.bytesReceived}/${transfer.totalSize}) — notifying Rust');
        transfer.sink.close();
        try { File(transfer.tempPath).deleteSync(); } catch (_) {}
        _reportTransferFailed(
            id, peerId, lane, 'Data channel closed mid-transfer');
      }
    }

    _notifyDisconnected(peerId, lane);

    if (!wasIntentional) {
      _log('[HOLLOW-WEBRTC-DART] Unexpected close with $peerId — Rust will drive reconnect if needed');
    }
  }

  /// Which lane a transfer of [kind] belongs to.
  static _Lane _laneForKind(String kind) =>
      kind == 'share_chunk' ? _Lane.share : _Lane.general;

  /// Whether a frame type may arrive on [lane]. Continuation frames (0xFF)
  /// carry no type of their own and are matched against their transfer's
  /// kind at dispatch instead.
  static bool _frameAllowedOnLane(int typeByte, _Lane lane) {
    if (lane == _Lane.share) {
      return typeByte == _kTypeShareChunk || typeByte == _kTypeContinuation;
    }
    return typeByte != _kTypeShareChunk;
  }

  void _handleConnectionState(_PeerConn conn, RTCPeerConnectionState state) {
    final peerId = conn.peerId;
    final lane = conn.lane;
    _log('[HOLLOW-WEBRTC-DART] PC state: $peerId (${_tag(lane)}) -> $state');
    if (!_isCurrent(conn)) return;
    if (state == RTCPeerConnectionState.RTCPeerConnectionStateConnected) {
      conn.everConnected = true;
      _logIceRoute(peerId, lane);
    }
    if (!conn.everConnected) {
      if (state == RTCPeerConnectionState.RTCPeerConnectionStateFailed) {
        final grace = conn.setupFailure ??= SetupFailureGrace(
          grace: setupFailureGrace,
          onExpired: () => _failConnection(conn),
        );
        if (!grace.isHolding) {
          _log('[HOLLOW-WEBRTC-DART] Connection failed before connect with '
              '$peerId (lane=${_tag(lane)}) — holding '
              '${grace.grace.inSeconds}s for a late candidate');
        }
        grace.note(state);
        return;
      }
      conn.setupFailure?.note(state);
    }
    if (state == RTCPeerConnectionState.RTCPeerConnectionStateFailed) {
      _failConnection(conn);
    }
    // Note: don't close on RTCPeerConnectionStateDisconnected — it can recover.
  }

  void _failConnection(_PeerConn conn) {
    final peerId = conn.peerId;
    final lane = conn.lane;
    _log('[HOLLOW-WEBRTC-DART] Connection FAILED with $peerId '
        '(lane=${_tag(lane)}) — closing');
    _cleanupConnection(peerId, lane);
    _notifyDisconnected(peerId, lane);
    if (lane == _Lane.share) {
      // STUN-only and unreachable: no TURN fallback by design (§7A).
      onShareConnectionFailed?.call(peerId);
    }
    // Let _onDataChannelClosed or the share tick drive reconnection when
    // it is actually needed.
  }

  Future<void> _logIceRoute(String peerId, _Lane lane) async {
    // Resolve the connection per attempt: glare or a reconnect can swap it
    // out mid-probe, and reporting a route for a superseded PC would feed
    // the gossip scorer a stale verdict.
    final route = await probeIceRoute(() => _connsFor(lane)[peerId]?.pc);
    if (route == null) {
      _log('[HOLLOW-WEBRTC-DART] ICE route to $peerId (${_tag(lane)}): no succeeded candidate pair found');
      return;
    }
    _log('[HOLLOW-WEBRTC-DART] ICE route to $peerId (${_tag(lane)}): $route');
    if (lane == _Lane.share) {
      // A relayed Share route means the §7A guarantee broke upstream of
      // here; say so loudly rather than quietly burning relay bandwidth.
      if (!route.isDirect) {
        _log('[HOLLOW-WEBRTC-DART] [SENTINEL] Share route to $peerId is NOT '
            'direct ($route) — Share must be STUN-only (HOLLOW_PLAN §7A)');
      }
      // Share routes stay out of the gossip peer scorer, which is built on
      // the general lane.
      return;
    }
    // Feed the route class into the gossip peer scorer so rotation drifts
    // toward direct peers.
    network_api
        .webrtcRouteReport(peerId: peerId, isDirect: route.isDirect)
        .catchError((_) {});
  }

  void _onDataChannelMessage(String peerId, Uint8List data, _Lane lane) {
    if (data.isEmpty) return;

    final typeByte = data[0];

    if (data.length == 1 && typeByte == _kTypePing) {
      final conn = _connsFor(lane)[peerId];
      if (conn?.dataChannel?.state == RTCDataChannelState.RTCDataChannelOpen) {
        conn!.dataChannel!.send(
            RTCDataChannelMessage.fromBinary(Uint8List.fromList([_kTypePong])));
      }
      return;
    }

    // Pong: compute the RTT and report it for peer scoring, on the general
    // lane only, since the scorer models the gossip overlay.
    if (data.length == 1 && typeByte == _kTypePong) {
      final sentAt = _pingSentAt.remove(_pingKey(peerId, lane));
      if (sentAt != null && lane == _Lane.general) {
        final rttMs = DateTime.now().difference(sentAt).inMilliseconds;
        network_api.webrtcPingReport(peerId: peerId, rttMs: rttMs);
      }
      return;
    }

    // Lane discipline: the Share channel carries share chunks and nothing
    // else. It is reachable by anyone holding a share link, including people
    // you have no relationship with, so it must not be a way into the file,
    // shard, screen-audio or gossip paths. Symmetrically, share chunks never
    // ride the general channel.
    if (!_frameAllowedOnLane(typeByte, lane)) {
      _log('[HOLLOW-WEBRTC-DART] Dropped frame type 0x'
          '${typeByte.toRadixString(16)} on the ${_tag(lane)} lane from $peerId');
      return;
    }

    // Screen audio packet: [0x03][seq:4][opus_data...]
    if (typeByte == _kTypeScreenAudio) {
      if (data.length > 1) {
        if (onScreenAudioReceived != null) {
          onScreenAudioReceived!.call(peerId, data.sublist(1));
        } else {
          _screenAudioMissCount++;
          if (_screenAudioMissCount <= 5) {
            _log('[HOLLOW-AU-SCREEN] RX audio packet but no callback set! (#$_screenAudioMissCount)');
          }
        }
      }
      return;
    }

      // [0x04][GossipCrdtOp JSON]: Rust validates and applies the op, then
      // re-floods it if new.
    if (typeByte == _kTypeGossipOp) {
      if (data.length > 1) {
        network_api
            .webrtcGossipOpReceived(
                senderPeerId: peerId, payload: data.sublist(1))
            .catchError((_) {});
      }
      return;
    }

    final sender = _streamSender(peerId, lane);
    if (typeByte == _kTypeContinuation) {
      // Continuation chunk: [0xFF][id:64][payload...]
      if (data.length < 65) return;
      final id = _extractId(data, 1);
      if (id == null) return;
      final transfer = _transfers[id];
      if (transfer == null) return;
      final verdict = rtcChunkVerdict(transfer, sender, data.length - 65);
      if (verdict == RtcChunk.drop) {
        _log('[HOLLOW-SECURITY] Dropped a continuation of $id from $peerId '
            '(${_tag(lane)}): another connection\'s stream');
        return;
      }
      if (verdict == RtcChunk.overflow) {
        _log('[HOLLOW-WEBRTC-DART] Dropped $id from $peerId: bytes past its '
            'declared ${transfer.totalSize}');
        _discardTransfer(id);
        return;
      }

      final payload = data.sublist(65);
      transfer.sink.add(payload);
      transfer.bytesReceived += payload.length;
      transfer.lastFrameAt = DateTime.now();

      if (transfer.bytesReceived - transfer.lastProgressReport >= 512 * 1024
          || transfer.bytesReceived >= transfer.totalSize) {
        _reportProgress(transfer);
      }

      if (transfer.bytesReceived >= transfer.totalSize) {
        _completeIncomingTransfer(id);
      }
    } else if (typeByte == _kTypeFile || typeByte == _kTypeShard || typeByte == _kTypeShareChunk) {
      // First chunk: [type:1][id:64][total_size:8][extra...][payload], where
      // extra is a u16 LE shard index, a u32 LE share-chunk index, or
      // nothing for a plain file.
      if (data.length < 73) return;
      final id = _extractId(data, 1);
      if (id == null) {
        _log('[HOLLOW-WEBRTC-DART] Dropped stream frame from $peerId: '
            'transfer id carries characters outside the allowlist');
        return;
      }
      final totalSize = ByteData.sublistView(data, 65, 73)
          .getUint64(0, Endian.little);

      int payloadStart = 73;
      int shardIndex = 0;
      int chunkIndex = 0;
      String kind;
      if (typeByte == _kTypeShard) {
        if (data.length < 75) return;
        shardIndex =
            ByteData.sublistView(data, 73, 75).getUint16(0, Endian.little);
        payloadStart = 75;
        kind = 'shard';
      } else if (typeByte == _kTypeShareChunk) {
        if (data.length < 77) return;
        chunkIndex =
            ByteData.sublistView(data, 73, 77).getUint32(0, Endian.little);
        payloadStart = 77;
        kind = 'share_chunk';
      } else {
        kind = 'file';
      }
      if (!rtcStreamIdFits(kind, id)) {
        _log('[HOLLOW-SECURITY] Dropped $kind stream from $peerId: $id is not '
            'a stream id');
        return;
      }

      final now = DateTime.now();
      final open = rtcStreamOpen(_transfers,
          id: id,
          sender: sender,
          kind: kind,
          totalSize: totalSize,
          firstPayload: data.length - payloadStart,
          now: now);
      if (open.refusal != null) {
        _log('[HOLLOW-SECURITY] Dropped stream $id from $peerId '
            '(${_tag(lane)}): ${open.refusal}');
        return;
      }
      // A stale copy of this id (re-sent with a new AES key, or idle past its
      // holder) and whatever the caps evict.
      for (final stale in open.evict) {
        _discardTransfer(stale);
      }

      final filesDir = _getFilesDir();
      // For share_chunk the sender packs chunk_index INTO the id, so
      // continuation messages route correctly with many parallel share
      // chunks in flight.
      final tempPath = '$filesDir/.webrtc_recv_$id.tmp';

      _log('[HOLLOW-WEBRTC-DART] Receiving $kind $id ($totalSize bytes) from $peerId');

      final file = File(tempPath);
      final sink = file.openWrite();

      final transfer = _IncomingTransfer(
        transferId: id,
        senderPeerId: peerId,
        sender: sender,
        lastFrameAt: now,
        totalSize: totalSize,
        kind: kind,
        shardIndex: shardIndex,
        chunkIndex: chunkIndex,
        tempPath: tempPath,
        sink: sink,
      );
      _transfers[id] = transfer;

      final payload = data.sublist(payloadStart);
      sink.add(payload);
      transfer.bytesReceived = payload.length;

      _reportProgress(transfer);

      if (transfer.bytesReceived >= transfer.totalSize) {
        _completeIncomingTransfer(id);
      }
    }
  }

  /// A file stream's progress goes to Rust, which knows which file its stream id
  /// names; the id alone names no card.
  void _reportProgress(_IncomingTransfer transfer) {
    transfer.lastProgressReport = transfer.bytesReceived;
    if (transfer.kind != 'file') return;
    network_api
        .webrtcTransferProgress(
          transferId: transfer.transferId,
          senderPeerId: transfer.senderPeerId,
          bytesReceived: BigInt.from(transfer.bytesReceived),
          totalBytes: BigInt.from(transfer.totalSize),
        )
        .catchError((_) {});
  }

  /// The connection a stream frame arrived on, lane included: a peer's Share
  /// and general channels are two senders.
  static String _streamSender(String peerId, _Lane lane) =>
      lane == _Lane.share ? '$peerId#share' : peerId;

  /// Drops an incoming transfer with its temp file, telling Rust nothing.
  void _discardTransfer(String id) {
    final old = _transfers.remove(id);
    if (old == null) return;
    old.sink.close();
    try { File(old.tempPath).deleteSync(); } catch (_) {}
    _log('[HOLLOW-WEBRTC-DART] Discarded transfer $id from ${old.senderPeerId}');
  }

  void _completeIncomingTransfer(String transferId) {
    final transfer = _transfers.remove(transferId);
    if (transfer == null) return;

    // Completion is triggered by the byte COUNTER, which can fire before the
    // async IOSink has durably flushed the tail to disk, especially when
    // several transfers share Dart's file-I/O thread pool. Signalling Rust
    // early means it reads a SHORT ciphertext and AES-GCM rejects it for the
    // missing auth tag, so after close() the on-disk length is VERIFIED
    // against totalSize before handing off.
    transfer.sink.close().then((_) async {
      final ok = await _verifyFlushedSize(transfer.tempPath, transfer.totalSize);
      if (!ok) {
        _log('[HOLLOW-WEBRTC-DART] Receive INCOMPLETE on disk: $transferId '
            '(expected ${transfer.totalSize} bytes) — treating as failed transfer');
        try { File(transfer.tempPath).deleteSync(); } catch (_) {}
        // Signal failure so Rust auto-retries the request (same as a transport drop).
        await _reportTransferFailed(
          transfer.transferId,
          transfer.senderPeerId,
          _laneForKind(transfer.kind),
          'Incomplete on disk (flush verify failed)',
        );
        return;
      }
      _log('[HOLLOW-WEBRTC-DART] Receive complete: $transferId (${transfer.bytesReceived} bytes)');
      onReceiveComplete?.call(
        transfer.transferId,
        transfer.tempPath,
        transfer.senderPeerId,
        transfer.kind,
        transfer.shardIndex,
      );
      if (transfer.kind == 'share_chunk') {
        // Hollow Share routes through a dedicated FFI that carries u32 chunk_index.
        network_api.webrtcShareChunkComplete(
          transferId: transfer.transferId,
          tempPath: transfer.tempPath,
          senderPeerId: transfer.senderPeerId,
          chunkIndex: transfer.chunkIndex,
        );
      } else {
        network_api.webrtcTransferComplete(
          transferId: transfer.transferId,
          tempPath: transfer.tempPath,
          senderPeerId: transfer.senderPeerId,
          kind: transfer.kind,
          shardIndex: transfer.shardIndex,
        );
      }
    });
  }

  /// After sink.close() the bytes should be flushed, but under concurrent
  /// multi-file I/O the on-disk length can briefly lag. Re-checks the size a
  /// few times with a short backoff; true once the file reaches [expected]
  /// bytes.
  Future<bool> _verifyFlushedSize(String path, int expected) async {
    const attempts = 5;
    for (var i = 0; i < attempts; i++) {
      try {
        final len = await File(path).length();
        if (len >= expected) return true;
      } catch (_) {
        // File not visible yet — fall through to retry.
      }
      if (i < attempts - 1) {
        await Future<void>.delayed(Duration(milliseconds: 20 * (i + 1)));
      }
    }
    return false;
  }

  void _resetIdleTimer(String peerId, [_Lane lane = _Lane.general]) {
    final conn = _connsFor(lane)[peerId];
    if (conn == null) return;
    _armIdleTimer(conn, lane);
  }

  /// Arms the idle timer on a specific connection rather than a peer id: a
  /// send can resolve to a channel keyed under a SIBLING device id, and
  /// keying the timer by the caller's id would leave that channel's timer
  /// un-reset.
  void _armIdleTimer(_PeerConn conn, _Lane lane) {
    final key = conn.peerId;
    conn.idleTimer?.cancel();
    conn.idleTimer = Timer(_kIdleTimeout, () {
      _log('[HOLLOW-WEBRTC-DART] Idle timeout for $key (${_tag(lane)})');
      if (lane == _Lane.share) {
        disconnectSharePeer(key);
      } else {
        disconnectPeer(key);
      }
      _notifyDisconnected(key, lane);
    });
  }

  String _generateConnId() {
    final r = Random.secure();
    return List.generate(
            16, (_) => r.nextInt(256).toRadixString(16).padLeft(2, '0'))
        .join();
  }

  Uint8List _padId(String id) {
    final padded = Uint8List(64);
    final bytes = utf8.encode(id);
    final len = min(bytes.length, 64);
    padded.setRange(0, len, bytes);
    return padded;
  }

  /// The id names the temp file, so the parser is the gate: null for any
  /// frame whose id could walk out of the files dir (see wire_transfer_id.dart).
  String? _extractId(Uint8List data, int offset) =>
      parseWireTransferId(data, offset);

  /// Cached files directory path.
  static String? _filesDirCache;
  String _getFilesDir() {
    _filesDirCache ??= _computeFilesDir();
    return _filesDirCache!;
  }

  static String _computeFilesDir() {
    final dir = '$hollowDataDir${Platform.pathSeparator}files';
    Directory(dir).createSync(recursive: true);
    return dir;
  }
}

class _PeerConn implements RtcSignalEndpoint {
  final RTCPeerConnection pc;
  RTCDataChannel? dataChannel;
  @override
  String connId;
  @override
  final String peerId;
  final bool isOfferer;
  final _Lane lane;
  Timer? idleTimer;
  Timer? keepaliveTimer;
  final RtcSendSlots sendSlots = RtcSendSlots();
  bool everConnected = false;
  SetupFailureGrace? setupFailure;

  /// Built relay-only (HOL-SEC-237): nothing but relay candidates may leave.
  final bool relayOnly;

  _PeerConn({
    required this.pc,
    required this.connId,
    required this.peerId,
    required this.isOfferer,
    this.lane = _Lane.general,
    this.relayOnly = false,
  });
}

class _IncomingTransfer implements RtcIncomingStream {
  final String transferId;
  final String senderPeerId;
  @override
  final String sender;
  @override
  final int totalSize;
  final String kind;
  final int shardIndex;
  final int chunkIndex;
  final String tempPath;
  final IOSink sink;
  @override
  int bytesReceived = 0;
  @override
  DateTime lastFrameAt;
  int lastProgressReport = 0;

  _IncomingTransfer({
    required this.transferId,
    required this.senderPeerId,
    required this.sender,
    required this.lastFrameAt,
    required this.totalSize,
    required this.kind,
    required this.shardIndex,
    this.chunkIndex = 0,
    required this.tempPath,
    required this.sink,
  });
}
