import 'dart:async';

import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/remote_audio_guard.dart';

/// A peer connection that negotiates audio and video sections the way
/// libwebrtc's Unified Plan does, for the parts the live mic swap and the
/// camera toggles lean on:
/// - `addTrack` REUSES the first transceiver of the track's kind whose sender
///   has no track, never sent and is not stopping
///   (`FindFirstTransceiverForAddedTrack`), else adds a sendrecv one whose
///   sender is named after the track unless a listed sender has that id
///   (`AddTrackUnifiedPlan`): a track added again once its old section left
///   the list gets a NEW sender with the OLD id; `removeTrack` drops send from
///   the direction;
/// - a remote offer's new section takes an addTrack transceiver of its kind
///   that has no mid yet, else a new recvonly one; a port-0 section stops its
///   transceiver;
/// - `currentDirection` is what the last completed negotiation settled, and a
///   stopped transceiver leaves the lists once negotiation completes;
/// - a rolled-back local offer takes back the mids it gave out, so the
///   transceiver can take the winning offer's section;
/// - with [modelReceivers], each transceiver's receiver is listed and
///   `onTrack` fires when its section starts receiving (again), as
///   libwebrtc's fired direction does;
/// - with [modelOfferToReceive], createOffer reads the legacy receive
///   constraints as the plugin and libwebrtc do: none given asks to receive
///   both kinds, true adds a recvonly transceiver when none receives, false
///   takes the receiving half off every transceiver of the kind.
/// SDP is a minimal text form (`m=<kind>`, `a=mid`, a direction) both ends
/// parse.
class FakeJsepPc implements RTCPeerConnection {
  FakeJsepPc(this.name) {
    // No plugin made this one: the guard's native call has nothing to reach.
    RemoteAudioGuard.debugSilence ??= (_, _) async {};
  }

  final String name;
  static int _mids = 0;
  static int _senders = 0;

  /// Lists receivers and fires `onTrack`; off, both stay silent as before.
  static bool modelReceivers = false;

  /// Applies the receive constraints of createOffer.
  static bool modelOfferToReceive = false;

  @override
  Function(RTCTrackEvent event)? onTrack;

  @override
  Function(RTCIceCandidate candidate)? onIceCandidate;

  @override
  Function(RTCPeerConnectionState state)? onConnectionState;

  final List<FakeJsepTransceiver> all = [];
  RTCSignalingState _state = RTCSignalingState.RTCSignalingStateStable;
  Map<String, _Section>? _remoteOffer;
  int remoteApplied = 0;
  bool closed = false;

  /// Runs before a close answers (a test holds one there).
  Future<void> Function()? beforeClosed;

  /// removeTrack fails, as on a connection native already gave up.
  bool removeTrackFails = false;

  /// This many addTrack calls fail.
  int addTrackFails = 0;

  /// Runs before getSenders answers; throwing fails it.
  void Function()? beforeSenders;

  /// removeTrack answers no, and the sender keeps its track.
  bool removeTrackRefused = false;

  /// While set, createOffer never answers: the #176 Windows soak froze
  /// inside a re-offer after a stop.
  bool createOfferHangs = false;

  /// As desktop builds before #176 did: the native side named a stopped
  /// section "stoped", and listing transceivers threw a null check while
  /// one was listed.
  bool listThrowsWhileStopping = false;

  /// Transceivers not stopped, as `getTransceivers` lists them.
  List<FakeJsepTransceiver> get live => all.where((t) => !t.stopped).toList();

  Future<void> _hop() => Future<void>.delayed(const Duration(milliseconds: 2));

  @override
  RTCSignalingState? get signalingState => _state;

  @override
  Future<RTCSignalingState?> getSignalingState() async => _state;

  @override
  RTCPeerConnectionState? get connectionState =>
      RTCPeerConnectionState.RTCPeerConnectionStateConnected;

  @override
  Future<List<RTCRtpTransceiver>> getTransceivers() async {
    await _hop();
    if (listThrowsWhileStopping && live.any((t) => t.stopping)) {
      String? none;
      none!.length; // the same TypeError the native parse raised
    }
    return List.of(live);
  }

  @override
  Future<List<RTCRtpSender>> getSenders() async {
    await _hop();
    beforeSenders?.call();
    return [for (final t in live) t.sender];
  }

  @override
  Future<List<RTCRtpReceiver>> getReceivers() async {
    await _hop();
    return modelReceivers ? [for (final t in live) t.receiver] : [];
  }

  /// Fires `onTrack` for each live section that receives now and did not.
  void _fireTracks(TransceiverDirection? Function(FakeJsepTransceiver t) dir) {
    for (final t in live) {
      final d = dir(t);
      final receives = d != null && _receives(d);
      if (!receives) {
        t.firedRecv = false;
        continue;
      }
      if (t.firedRecv) continue;
      t.firedRecv = true;
      if (modelReceivers && onTrack != null) {
        onTrack!(RTCTrackEvent(
          receiver: t.receiver,
          streams: [FakeJsepStream('rs-${t.receiver.receiverId}')],
          track: t.receiver.track!,
          transceiver: t,
        ));
      }
    }
  }

  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async => [];

  @override
  Future<RTCRtpSender> addTrack(MediaStreamTrack track,
      [MediaStream? stream]) async {
    await _hop();
    if (addTrackFails > 0) {
      addTrackFails--;
      throw StateError('$name: addTrack');
    }
    final kind = track.kind ?? 'audio';
    for (final t in live) {
      final s = t.sender;
      if (t.kind == kind && s.track == null && !s.everSent && !t.stopping) {
        s.track = track;
        t.direction = t.direction == TransceiverDirection.RecvOnly
            ? TransceiverDirection.SendRecv
            : TransceiverDirection.SendOnly;
        return s;
      }
    }
    final n = _senders++;
    final id = track.id;
    final taken = id == null || live.any((t) => t.sender.senderId == id);
    final t = FakeJsepTransceiver(
        FakeJsepSender(taken ? '$name-s$n' : id)..track = track,
        TransceiverDirection.SendRecv,
        kind: kind,
        fromAddTrack: true,
        receiver: FakeJsepReceiver('$name-r$n', kind));
    all.add(t);
    return t.sender;
  }

  /// Always a section of its own; [init] gives its direction.
  @override
  Future<RTCRtpTransceiver> addTransceiver(
      {MediaStreamTrack? track,
      RTCRtpMediaType? kind,
      RTCRtpTransceiverInit? init}) async {
    await _hop();
    final n = _senders++;
    final media = track?.kind ??
        (kind == RTCRtpMediaType.RTCRtpMediaTypeVideo ? 'video' : 'audio');
    final t = FakeJsepTransceiver(FakeJsepSender('$name-s$n')..track = track,
        init?.direction ?? TransceiverDirection.SendRecv,
        kind: media, receiver: FakeJsepReceiver('$name-r$n', media))
      ..streams = init?.streams ?? const [];
    all.add(t);
    return t;
  }

  @override
  Future<bool> removeTrack(RTCRtpSender sender) async {
    await _hop();
    if (removeTrackFails) throw StateError('$name: removeTrack');
    if (removeTrackRefused) return false;
    for (final t in live) {
      if (!identical(t.sender, sender)) continue;
      t.sender.track = null;
      t.direction = switch (t.direction) {
        TransceiverDirection.SendRecv => TransceiverDirection.RecvOnly,
        TransceiverDirection.SendOnly => TransceiverDirection.Inactive,
        final d => d,
      };
      return true;
    }
    return false;
  }

  @override
  Future<RTCSessionDescription> createOffer(
      [Map<String, dynamic>? constraints]) async {
    await _hop();
    if (createOfferHangs) await Completer<void>().future;
    if (modelOfferToReceive) _applyReceive(constraints);
    final out = <String, _Section>{};
    for (final t in live) {
      if (t.mid.isEmpty) {
        if (t.stopping) continue;
        t.mid = 'm${_mids++}';
        t.midUnsettled = true;
      }
      out[t.mid] = _Section(t.stopping ? null : t.direction, t.kind);
    }
    return RTCSessionDescription(_write(out), 'offer');
  }

  void _applyReceive(Map<String, dynamic>? constraints) {
    final asked = constraints == null
        ? const {'OfferToReceiveAudio': true, 'OfferToReceiveVideo': true}
        : constraints['mandatory'] as Map? ?? const {};
    for (final (key, kind) in [
      ('OfferToReceiveAudio', 'audio'),
      ('OfferToReceiveVideo', 'video'),
    ]) {
      final want = asked[key];
      final ofKind = live.where((t) => t.kind == kind && !t.stopping).toList();
      if (want == true && !ofKind.any((t) => _receives(t.direction))) {
        final n = _senders++;
        all.add(FakeJsepTransceiver(
            FakeJsepSender('$name-s$n'), TransceiverDirection.RecvOnly,
            kind: kind, receiver: FakeJsepReceiver('$name-r$n', kind)));
      } else if (want == false) {
        for (final t in ofKind.where((t) => _receives(t.direction))) {
          t.direction = _sends(t.direction)
              ? TransceiverDirection.SendOnly
              : TransceiverDirection.Inactive;
        }
      }
    }
  }

  /// Whether this end plays sound its far end sends.
  bool get hearsPeer => live.any((t) =>
      t.kind == 'audio' && t.current != null && _receives(t.current!));

  @override
  Future<RTCSessionDescription> createAnswer(
      [Map<String, dynamic>? constraints]) async {
    await _hop();
    final offer = _remoteOffer!;
    final out = <String, _Section>{};
    offer.forEach((mid, remote) {
      final t = live.where((t) => t.mid == mid).firstOrNull;
      if (t == null || t.stopping || remote.dir == null) {
        out[mid] = _Section(null, remote.kind);
        return;
      }
      out[mid] = _Section(_answerDir(t.direction, remote.dir!), remote.kind);
    });
    return RTCSessionDescription(_write(out), 'answer');
  }

  @override
  Future<void> setLocalDescription(RTCSessionDescription d) async {
    await _hop();
    if (d.type == 'rollback') {
      for (final t in live.where((t) => t.midUnsettled)) {
        t.mid = '';
        t.midUnsettled = false;
      }
      _state = RTCSignalingState.RTCSignalingStateStable;
      return;
    }
    final parsed = _read(d.sdp!);
    if (d.type == 'offer') {
      if (_state != RTCSignalingState.RTCSignalingStateStable) {
        throw StateError('$name: setLocal(offer) in $_state');
      }
      _state = RTCSignalingState.RTCSignalingStateHaveLocalOffer;
    } else {
      if (_state != RTCSignalingState.RTCSignalingStateHaveRemoteOffer) {
        throw StateError('$name: setLocal(answer) in $_state');
      }
      _settle(parsed, weAnswered: true);
      _remoteOffer = null;
      _state = RTCSignalingState.RTCSignalingStateStable;
    }
  }

  @override
  Future<void> setRemoteDescription(RTCSessionDescription d) async {
    await _hop();
    if (d.type == 'rollback') {
      // The track event it brought is taken back and fires again next time.
      for (final t in live) {
        final now = t.current;
        t.firedRecv = t.firedRecv && now != null && _receives(now);
      }
      _remoteOffer = null;
      _state = RTCSignalingState.RTCSignalingStateStable;
      return;
    }
    remoteApplied++;
    final parsed = _read(d.sdp!);
    if (d.type == 'offer') {
      // A second offer in a row replaces the first, as in the engine.
      if (_state != RTCSignalingState.RTCSignalingStateStable &&
          _state != RTCSignalingState.RTCSignalingStateHaveRemoteOffer) {
        throw StateError('$name: setRemote(offer) in $_state');
      }
      parsed.forEach((mid, s) {
        var t = live.where((t) => t.mid == mid).firstOrNull;
        if (t == null && s.dir != null) {
          t = live
              .where((t) =>
                  t.kind == s.kind &&
                  t.mid.isEmpty &&
                  t.fromAddTrack &&
                  !t.stopping)
              .firstOrNull;
          if (t != null) {
            t.mid = mid;
          } else {
            final n = _senders++;
            t = FakeJsepTransceiver(FakeJsepSender('$name-s$n'),
                TransceiverDirection.RecvOnly,
                kind: s.kind,
                receiver: FakeJsepReceiver('$name-r$n', s.kind))
              ..mid = mid;
            all.add(t);
          }
        }
        if (t != null && s.dir == null) t.stopping = true;
      });
      _remoteOffer = parsed;
      _state = RTCSignalingState.RTCSignalingStateHaveRemoteOffer;
      _fireTracks((t) {
        final s = parsed[t.mid];
        if (s == null || s.dir == null || t.stopping) return t.current;
        return _answerDir(t.direction, s.dir!);
      });
    } else {
      if (_state != RTCSignalingState.RTCSignalingStateHaveLocalOffer) {
        throw StateError('$name: setRemote(answer) in $_state');
      }
      _settle(parsed, weAnswered: false);
      _state = RTCSignalingState.RTCSignalingStateStable;
      _fireTracks((t) => t.current);
    }
  }

  /// Completes a negotiation from the answer's sections.
  void _settle(Map<String, _Section> answer, {required bool weAnswered}) {
    for (final t in live) {
      t.midUnsettled = false;
      if (t.mid.isEmpty) continue;
      final s = answer[t.mid];
      if (s == null) continue;
      if (s.dir == null || t.stopping) {
        t.stopped = true;
        t.current = TransceiverDirection.Stopped;
        continue;
      }
      t.current = weAnswered ? s.dir! : _reverse(s.dir!);
      if (_sends(t.current!) && t.sender.track != null) {
        t.sender.everSent = true;
      }
    }
  }

  /// Whether [trackId], sent by this end, reaches [to] on a live section.
  bool deliversTo(FakeJsepPc to, String trackId) {
    for (final t in live) {
      if (t.sender.track?.id != trackId) continue;
      if (t.current == null || !_sends(t.current!)) return false;
      final far = to.live.where((x) => x.mid == t.mid).firstOrNull;
      return far != null && far.current != null && _receives(far.current!);
    }
    return false;
  }

  @override
  Future<void> close() async {
    closed = true;
    await beforeClosed?.call();
  }

  @override
  Future<void> dispose() async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class _Section {
  _Section(this.dir, this.kind);

  /// Null = rejected (port 0).
  final TransceiverDirection? dir;
  final String kind;
}

bool _sends(TransceiverDirection d) =>
    d == TransceiverDirection.SendRecv || d == TransceiverDirection.SendOnly;
bool _receives(TransceiverDirection d) =>
    d == TransceiverDirection.SendRecv || d == TransceiverDirection.RecvOnly;

TransceiverDirection _reverse(TransceiverDirection d) => switch (d) {
      TransceiverDirection.SendOnly => TransceiverDirection.RecvOnly,
      TransceiverDirection.RecvOnly => TransceiverDirection.SendOnly,
      final other => other,
    };

TransceiverDirection _answerDir(
    TransceiverDirection local, TransceiverDirection remote) {
  final send = _sends(local) && _receives(remote);
  final recv = _receives(local) && _sends(remote);
  if (send && recv) return TransceiverDirection.SendRecv;
  if (send) return TransceiverDirection.SendOnly;
  if (recv) return TransceiverDirection.RecvOnly;
  return TransceiverDirection.Inactive;
}

const _dirNames = {
  TransceiverDirection.SendRecv: 'sendrecv',
  TransceiverDirection.SendOnly: 'sendonly',
  TransceiverDirection.RecvOnly: 'recvonly',
  TransceiverDirection.Inactive: 'inactive',
};

String _write(Map<String, _Section> sections) {
  final b = StringBuffer('v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n');
  sections.forEach((mid, s) {
    b.write('m=${s.kind} ${s.dir == null ? 0 : 9} UDP/TLS/RTP/SAVPF 0\r\n');
    b.write('a=mid:$mid\r\n');
    b.write('a=${_dirNames[s.dir] ?? 'inactive'}\r\n');
  });
  return b.toString();
}

Map<String, _Section> _read(String sdp) {
  final out = <String, _Section>{};
  String? mid;
  var rejected = false;
  var kind = 'audio';
  for (final line in sdp.split('\r\n')) {
    if (line.startsWith('m=')) {
      rejected = line.split(' ')[1] == '0';
      kind = line.split(' ')[0].substring(2);
    } else if (line.startsWith('a=mid:')) {
      mid = line.substring(6);
    } else if (mid != null) {
      final dir = _dirNames.entries
          .where((e) => 'a=${e.value}' == line)
          .map((e) => e.key)
          .firstOrNull;
      if (dir != null) {
        out[mid] = _Section(rejected ? null : dir, kind);
        mid = null;
      }
    }
  }
  return out;
}

class FakeJsepSender implements RTCRtpSender {
  FakeJsepSender(this.senderId);

  @override
  final String senderId;

  @override
  MediaStreamTrack? track;

  bool everSent = false;

  @override
  RTCRtpParameters parameters = RTCRtpParameters(encodings: [RTCRtpEncoding()]);

  /// The rate the sender was last held to once it could be held: native drops
  /// what is set before its section is negotiated, and still says yes.
  int? heldBps;
  double? heldScale;

  @override
  Future<bool> setParameters(RTCRtpParameters parameters) async {
    if (!everSent) return true;
    final e = parameters.encodings!.first;
    heldBps = e.active ? e.maxBitrate : 0;
    heldScale = e.scaleResolutionDownBy;
    return true;
  }

  @override
  Future<void> replaceTrack(MediaStreamTrack? track) async =>
      this.track = track;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class FakeJsepTransceiver implements RTCRtpTransceiver {
  FakeJsepTransceiver(this.sender, this.direction,
      {this.kind = 'audio', this.fromAddTrack = false, FakeJsepReceiver? receiver})
      : receiver = receiver ?? FakeJsepReceiver('${sender.senderId}-r', kind);

  @override
  final FakeJsepSender sender;

  @override
  final FakeJsepReceiver receiver;

  /// The streams it was added with (`addTransceiver`).
  List<MediaStream> streams = const [];

  /// Whether `onTrack` fired since the section last stopped receiving.
  bool firedRecv = false;
  final String kind;
  final bool fromAddTrack;
  TransceiverDirection direction;
  TransceiverDirection? current;
  bool stopping = false;
  bool stopped = false;

  /// A mid our own offer gave out that no negotiation completed yet.
  bool midUnsettled = false;

  @override
  String mid = '';

  /// What native reports for a listed transceiver: its direction reads
  /// stopped from the stop on, before negotiation removes it.
  @override
  bool get stoped => stopping || stopped;

  @override
  Future<TransceiverDirection?> getCurrentDirection() async =>
      stopped ? TransceiverDirection.Stopped : current;

  @override
  Future<TransceiverDirection> getDirection() async =>
      stopping ? TransceiverDirection.Stopped : direction;

  @override
  Future<void> setDirection(TransceiverDirection direction) async =>
      this.direction = direction;

  @override
  Future<void> stop() async => stopping = true;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class FakeJsepTrack implements MediaStreamTrack {
  FakeJsepTrack(this.id, {this.kind = 'audio'});

  @override
  final String id;

  @override
  final String? kind;

  @override
  bool enabled = true;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class FakeJsepReceiver implements RTCRtpReceiver {
  FakeJsepReceiver(this.receiverId, String kind)
      : track = FakeJsepTrack('rt-$receiverId', kind: kind);

  @override
  final String receiverId;

  @override
  final MediaStreamTrack? track;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class FakeJsepStream implements MediaStream {
  FakeJsepStream(this.id);

  @override
  final String id;

  @override
  String get ownerTag => 'remote';

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}
