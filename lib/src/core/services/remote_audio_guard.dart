import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

import 'frame_cryptor_service.dart';
import 'remote_track_volume.dart';
import 'sdp_sections.dart';

/// Keeps every sound a peer sends on one connection under our volume and our
/// decryptor (HOL-SEC-313).
///
/// The engine ties both to the ONE sender id (`a=ssrc`) the peer's description
/// names; sound under any other id plays through the connection's default for
/// unnamed senders, at full volume and undecrypted. That default takes the
/// volume of a section whose sender is not named YET, so each audio section is
/// silenced before its sender is named, and never raised while it has none.
///
/// EVERY description of the connection, local ones and rollbacks included,
/// goes through [setLocal] and [setRemote], every track event through [track],
/// every volume through [refreshVolumes]. One guard per connection. A leg that
/// must stay silent until something opens it answers 0 from [volumeOf] until
/// then, and calls [refreshVolumes] when it opens.
///
/// It also plays a voice only while a decryptor sits on its section: what the
/// peer sealed is noise without one, and what it did not seal is not wanted.
/// That is read from [cryptors] each time, never kept here, so no path that
/// binds, drops or fails to make a decryptor can leave a voice silent by
/// mistake; the service says when to look again ([SealedPlayback]).
class RemoteAudioGuard implements SealedPlayback {
  RemoteAudioGuard(this.pc,
      {required this.volumeOf,
      required this.name,
      required this.cryptors,
      this.kindOf,
      this.onUnopened,
      void Function(String)? log})
      : _log = log ?? debugPrint;

  final RTCPeerConnection pc;

  /// The name [cryptors] keeps this connection's decryptors under.
  final String name;

  /// Null while there is none yet: every voice then waits for one.
  final FrameCryptorService? Function() cryptors;

  /// The decryptor kind a voice goes under; null = 'audio'.
  final String Function(RTCRtpReceiver receiver)? kindOf;

  /// A voice the peer sends has had no decryptor for [unopenedGrace], and again
  /// every [unopenedBeat] until it has. The owner heals; [keyed] is false while
  /// there is no key to make one with.
  final void Function(bool keyed)? onUnopened;

  static Duration unopenedGrace = const Duration(seconds: 3);
  static Duration unopenedBeat = const Duration(seconds: 6);

  /// After a decryptor lands on a playing section its voice waits until what
  /// the jitter buffer held by then has played out: at least [settle], looked
  /// at every [settleBeat], [settleAtMost] whatever the engine says.
  static Duration settle = const Duration(milliseconds: 200);
  static Duration settleBeat = const Duration(milliseconds: 100);
  static Duration settleAtMost = const Duration(seconds: 2);

  /// How loud a received voice should play right now. Read again right before
  /// each native call, so the newest wish is always the last one sent.
  final double Function(RTCRtpReceiver receiver) volumeOf;

  final void Function(String) _log;

  /// Stands in for the native call on connections no plugin made.
  @visibleForTesting
  static Future<void> Function(RTCPeerConnection pc, List<String> mids)?
      debugSilence;

  /// Audio sections whose default for unnamed senders is silence.
  Set<String> _silenced = {};

  /// Audio sections whose sender the last remote description named.
  Set<String> _named = {};

  /// Both, as of the last completed negotiation: what a rollback returns to.
  Set<String> _stableSilenced = {}, _stableNamed = {};

  /// The ids made up for sections that named none, kept so a re-offer does
  /// not restart them.
  Map<String, int> _madeUp = {};

  /// What the receivers of this connection are named after, with their mid.
  /// The engine names one after the track id its section states, and level and
  /// decryptor go by that name, so two sections may never share it. Random, so
  /// no other section and no other connection can state it either.
  final String _trackTag = [
    for (var i = 0; i < 4; i++)
      math.Random.secure().nextInt(0x10000).toRadixString(16).padLeft(4, '0'),
  ].join();

  bool _closed = false;

  /// The silence of a leg on its way out, once [hush] asked for it.
  Future<void>? _hushed;

  /// Nothing is raised, asked for or waited for any more.
  bool get _over => _closed || _hushed != null;

  /// Receivers whose voice waits for the jitter buffer, each with its own wait.
  final Map<String, Object> _settling = {};
  Timer? _unopened;
  bool _saidUnopened = false;

  /// Receiver id to its section, and to the volume last sent for it.
  Map<String, String> _midOf = {};
  final Map<String, double> _sent = {};

  Future<void> _queue = Future.value();
  int _rollbacksWaiting = 0;
  bool _applyingRemote = false;
  final List<void Function()> _heldTracks = [];
  bool _applyingLocal = false;
  final List<void Function()> _heldCandidates = [];

  int _wish = 0;
  Future<bool>? _pass;
  Timer? _again;

  /// The level on its way to the engine, or the last one that was.
  Future<bool> _sending = Future.value(true);

  Future<void> setLocal(RTCSessionDescription d) => d.type == 'rollback'
      ? _rollback(() => pc.setLocalDescription(d))
      : _oneAtATime(() => _setLocal(d));

  Future<void> setRemote(RTCSessionDescription d) => d.type == 'rollback'
      ? _rollback(() => pc.setRemoteDescription(d))
      : _oneAtATime(() => _setRemote(d));

  /// Runs [handler] for a track event, after the description that brought it
  /// has named its sender: a decryptor bound earlier misses the stream.
  void track(void Function() handler) {
    if (_applyingRemote) {
      _heldTracks.add(handler);
    } else {
      handler();
    }
  }

  /// Runs [handler] for a local ICE candidate, after the caller of [setLocal]
  /// had its turn: a candidate that overtakes its offer is dropped by the peer
  /// with the leg it replaces.
  void candidate(void Function() handler) {
    if (_applyingLocal || _heldCandidates.isNotEmpty) {
      _heldCandidates.add(handler);
    } else {
      handler();
    }
  }

  /// What [receiver] may play at now: [volumeOf], or 0 while its section has
  /// no named sender or no decryptor.
  double volumeNow(RTCRtpReceiver receiver) =>
      _named.contains(_midOf[receiver.receiverId]) &&
              _opens(receiver) &&
              !_settling.containsKey(receiver.receiverId)
          ? volumeOf(receiver)
          : 0.0;

  bool _opens(RTCRtpReceiver r) =>
      cryptors()?.opens(name, r.receiverId, kind: kindOf?.call(r) ?? 'audio') ??
      false;

  /// Hears from the cryptor service from now on. Every description and volume
  /// pass does this; call it when the service is made later than the leg.
  void attach() {
    if (!_over) cryptors()?.playsFor(name, this);
  }

  /// Silence for good, landed once this answers, for a leg that ends while its
  /// connection still runs: from here on it leaves its [name] to the next one,
  /// and a decryptor of it that goes meanwhile waits for the silence.
  Future<void> hush() => _hushed ??= _silenceAll();

  Future<void> _silenceAll() async {
    _unopened?.cancel();
    _again?.cancel();
    _settling.clear();
    final mids = [
      for (final e in _sent.entries)
        if (e.value > 0 && _midOf[e.key] != null) _midOf[e.key]!,
    ];
    _sent.updateAll((_, _) => 0);
    if (_closed || mids.isEmpty) return;
    try {
      // Asked for before anything else runs, so no later raise overtakes it.
      await (debugSilence?.call(pc, mids) ?? Helper.silenceReceivers(pc, mids));
    } catch (e) {
      _log('[HOLLOW-AUDIO] silencing the ended $name failed: $e');
    }
  }

  /// The connection is going: nothing plays, asks or waits any more.
  void close() {
    _closed = true;
    _unopened?.cancel();
    _again?.cancel();
    _settling.clear();
    cryptors()?.stopsPlaying(name, this);
  }

  @override
  Future<void> onClosing(String receiverId) async {
    if (_hushed != null) return _hushed;
    _settling.remove(receiverId);
    final mid = _midOf[receiverId];
    // A drop with nothing made after it starts no pass of its own.
    _armUnopened();
    if (_closed || mid == null || (_sent[receiverId] ?? 0) == 0) return;
    _sent[receiverId] = 0;
    final list = [mid];
    // Landed, not queued: the next native call takes the decryptor away.
    await (debugSilence?.call(pc, list) ?? Helper.silenceReceivers(pc, list));
  }

  @override
  void onOpened(String receiverId) {
    if (_over) return;
    _settling.remove(receiverId);
    // A section not listed yet is a new one, whose buffer may hold sound too.
    final mid = _midOf[receiverId];
    if ((mid == null || _named.contains(mid)) &&
        pc.connectionState ==
            RTCPeerConnectionState.RTCPeerConnectionStateConnected) {
      unawaited(_settle(receiverId, _settling[receiverId] = Object()));
    } else {
      unawaited(refreshVolumes());
    }
  }

  /// Holds [receiverId]'s voice until the sound playing came in after now. A
  /// fixed wait does not do: after an ICE restart the buffer is over half a
  /// second deep, and the sealed frames in it play as noise.
  Future<void> _settle(String receiverId, Object wait) async {
    final since = Stopwatch()..start();
    ({double delay, double count})? last;
    while (since.elapsed < settleAtMost) {
      await Future<void>.delayed(settleBeat);
      final now = await _playedOut(receiverId);
      if (!identical(_settling[receiverId], wait)) return;
      if (now == null) {
        if (since.elapsed >= settle) break;
        continue;
      }
      final before = last;
      last = now;
      if (before == null || now.count <= before.count) continue;
      // What played during the last beat had waited this long.
      final waited = (now.delay - before.delay) / (now.count - before.count);
      final age = (since.elapsed - settleBeat).inMicroseconds / 1e6;
      if (since.elapsed >= settle && age >= waited) break;
    }
    _settling.remove(receiverId);
    await refreshVolumes();
  }

  /// The engine's running totals for [receiverId]'s section: seconds waited in
  /// the jitter buffer, and samples that left it.
  Future<({double delay, double count})?> _playedOut(String receiverId) async {
    try {
      final reports = await pc.getStats().timeout(settleBeat * 3);
      for (final r in reports) {
        if (r.type != 'inbound-rtp' || r.values['mid'] != _midOf[receiverId]) {
          continue;
        }
        double? figure(String key) => double.tryParse('${r.values[key]}');
        final delay = figure('jitterBufferDelay');
        final count = figure('jitterBufferEmittedCount');
        if (delay != null && count != null && count > 0) {
          return (delay: delay, count: count);
        }
      }
    } catch (_) {}
    return null;
  }

  /// Keeps asking for a decryptor while a voice the peer sends has none, so
  /// silence is never the quiet end of it.
  void _watchUnopened(List<RTCRtpReceiver> voices) {
    if (_waits(voices)) {
      _armUnopened();
    } else {
      _unopened?.cancel();
      _unopened = null;
      _saidUnopened = false;
    }
  }

  bool _waits(List<RTCRtpReceiver> voices) => voices
      .any((r) => _named.contains(_midOf[r.receiverId]) && !_opens(r));

  void _armUnopened() {
    if (_over) return;
    _unopened ??= Timer(
        _saidUnopened ? unopenedBeat : unopenedGrace, _stillUnopened);
  }

  Future<void> _stillUnopened() async {
    _unopened = null;
    // Not up yet: nothing is sent, and connecting asks for a pass.
    if (_over ||
        pc.connectionState !=
            RTCPeerConnectionState.RTCPeerConnectionStateConnected) {
      return;
    }
    try {
      if (_waits(await voices()) && !_over) {
        final keyed = cryptors()?.isEnabled ?? false;
        if (!_saidUnopened) {
          _saidUnopened = true;
          _log('[HOLLOW-AUDIO] a voice of $name stays silent: '
              '${keyed ? 'its decryptor could not be made' : 'no key for it yet'}');
        }
        onUnopened?.call(keyed);
      }
    } catch (e) {
      _log('[HOLLOW-AUDIO] looking for a silent voice of $name failed: $e');
      _armUnopened();
    }
    await refreshVolumes();
  }

  /// Brings every received voice to [volumeNow]. Calls made meanwhile join
  /// the running pass, which runs again for them. False when a voice did not
  /// take its volume.
  Future<bool> refreshVolumes() {
    if (_over) return Future.value(true);
    attach();
    _wish++;
    return _pass ??= Future.microtask(_runPasses);
  }

  /// This connection's received voices, for a caller that needs them named
  /// ([volumeNow] knows each afterwards).
  Future<List<RTCRtpReceiver>> voices() async {
    final out = <RTCRtpReceiver>[];
    final midOf = <String, String>{};
    for (final t in await pc.getTransceivers()) {
      final r = t.receiver;
      if (r.track?.kind != 'audio') continue;
      midOf[r.receiverId] = t.mid;
      out.add(r);
    }
    _midOf = midOf;
    _sent.removeWhere((id, _) => !midOf.containsKey(id));
    return out;
  }

  /// The received voice a decryptor belongs on: the one whose section the peer
  /// sends on, never simply the newest (a microphone change leaves an idle one
  /// behind). When several send, or none, the voice [bound] names (the receiver
  /// id it sits on now) stays, for a move would be a guess. Null = leave the
  /// binding alone. [skip]: voices that have a decryptor of their own.
  Future<RTCRtpReceiver?> voiceToOpen(String? bound,
      {bool Function(RTCRtpReceiver receiver)? skip}) async {
    final all = [
      for (final r in await voices())
        if (!(skip?.call(r) ?? false)) r,
    ];
    final sending =
        all.where((r) => _named.contains(_midOf[r.receiverId])).toList();
    final candidates = sending.isEmpty ? all : sending;
    return candidates.where((r) => r.receiverId == bound).firstOrNull ??
        sending.lastOrNull;
  }

  Future<bool> _runPasses() async {
    var ok = true;
    try {
      int seen;
      do {
        seen = _wish;
        ok = true;
        final heard = await voices();
        _watchUnopened(heard);
        for (final r in heard) {
          // The wish may already be the next session's.
          if (_over) return ok;
          final id = r.receiverId;
          final last = _sent[id];
          final volume = volumeNow(r);
          // Never raised: the native silence still holds it.
          if (volume == 0 && last == null) continue;
          // A raise waits for the description under way, which ends in a pass
          // of its own; turning down never waits.
          if (_applyingRemote && volume > (last ?? 0)) continue;
          _sent[id] = volume;
          if (!await (_sending = setRemoteReceiverVolume(volume, r))) {
            ok = false;
            if (_named.contains(_midOf[id])) _askAgain();
          }
        }
      } while (seen != _wish);
    } catch (e) {
      ok = false;
      _log('[HOLLOW-AUDIO] volume pass failed: $e');
      _askAgain();
    } finally {
      _pass = null;
    }
    return ok;
  }

  /// A voice that did not take its level tries again, for as long as it takes.
  void _askAgain() {
    if (_over ||
        pc.connectionState ==
            RTCPeerConnectionState.RTCPeerConnectionStateClosed) {
      return;
    }
    _again ??= Timer(unopenedBeat, () {
      _again = null;
      unawaited(refreshVolumes());
    });
  }

  Future<void> _oneAtATime(Future<void> Function() step) {
    final run = _queue.then((_) => step());
    _queue = run.catchError((_) {});
    return run;
  }

  Future<void> _rollback(Future<void> Function() native) {
    _rollbacksWaiting++;
    return _oneAtATime(() async {
      try {
        await native();
        _silenced = {..._stableSilenced};
        _named = {..._stableNamed};
      } finally {
        _rollbacksWaiting--;
      }
    });
  }

  Future<void> _setLocal(RTCSessionDescription d) async {
    _applyingLocal = true;
    try {
      await _applyLocal(d);
    } finally {
      _applyingLocal = false;
      // A turn of the event loop later, as the engine's own events come.
      if (_heldCandidates.isNotEmpty) Timer.run(_releaseCandidates);
    }
  }

  void _releaseCandidates() {
    final held = List.of(_heldCandidates);
    _heldCandidates.clear();
    for (final handler in held) {
      handler();
    }
  }

  Future<void> _applyLocal(RTCSessionDescription d) async {
    final live = GuardedSdp.read(d.sdp ?? '').liveAudio;
    await pc.setLocalDescription(d);
    // A section stopped here can come back under the same mid as a new one.
    _silenced.retainAll(live);
    _named.retainAll(live);
    try {
      // Nothing plays on a new section of ours before the peer's answer.
      await _silence(live.difference(_silenced));
      // The offer would leave after the rollback that already gave it up.
      if (d.type == 'offer' && _rollbacksWaiting > 0) {
        throw StateError('offer rolled back before it was sent');
      }
    } catch (_) {
      if (d.type == 'offer' && _rollbacksWaiting == 0) {
        await _backToStable(() => pc
            .setLocalDescription(RTCSessionDescription('', 'rollback')));
      }
      rethrow;
    }
    if (d.type == 'answer') _settled();
  }

  Future<void> _setRemote(RTCSessionDescription d) async {
    attach();
    final offer = d.type == 'offer';
    if (!offer && d.type != 'answer') {
      throw FormatException('unexpected description type ${d.type}');
    }
    final sdp =
        GuardedSdp.read(d.sdp ?? '', madeUp: _madeUp, trackTag: _trackTag);
    _madeUp = sdp.madeUp;
    final fresh = sdp.liveAudio.difference(_silenced);
    if (!offer && fresh.isNotEmpty) {
      throw StateError('answer opens audio sections we never offered');
    }
    _applyingRemote = true;
    var applied = false;
    var done = false;
    try {
      // A raise already on its way lands while its sender is still named.
      await _sending;
      Future<void> apply({Set<String> unnamed = const {}}) async {
        await pc.setRemoteDescription(
            RTCSessionDescription(sdp.write(unnamed: unnamed), d.type));
        applied = true;
      }

      if (fresh.any(sdp.sendingAudio.contains)) {
        await apply(unnamed: fresh);
        await _silence(fresh);
        await apply();
      } else {
        await apply();
        await _silence(fresh);
      }
      _silenced.retainAll(sdp.liveAudio);
      _named = {...sdp.sendingAudio};
      if (!offer) _settled();
      done = true;
    } finally {
      // Never while our own offer is pending: this would take that one back.
      if (!done && offer && applied) {
        await _backToStable(() =>
            pc.setRemoteDescription(RTCSessionDescription('', 'rollback')));
      }
      _applyingRemote = false;
      final held = done ? List.of(_heldTracks) : const <void Function()>[];
      _heldTracks.clear();
      // Before the volume: a voice the share redirect takes must be its own
      // before it is raised here.
      for (final handler in held) {
        try {
          handler();
        } catch (e) {
          _log('[HOLLOW-AUDIO] track handler failed: $e');
        }
      }
      // A raise asked for meanwhile waited for this, failed or not.
      // Never awaited: a slider in motion keeps the pass going, and the answer
      // and the peer's candidates wait for this description.
      unawaited(refreshVolumes());
    }
  }

  /// [sdp] with its audio tracks under the ids their receivers have here.
  String withOurTrackIds(String sdp) =>
      GuardedSdp.read(sdp, trackTag: _trackTag).write();

  Future<void> _silence(Set<String> mids) async {
    if (mids.isEmpty) return;
    final list = mids.toList();
    await (debugSilence?.call(pc, list) ?? Helper.silenceReceivers(pc, list));
    _silenced.addAll(mids);
  }

  /// Best effort, inside a description that already failed.
  Future<void> _backToStable(Future<void> Function() rollback) async {
    _silenced = {..._stableSilenced};
    _named = {..._stableNamed};
    try {
      await rollback();
    } catch (e) {
      _log('[HOLLOW-AUDIO] rollback after a failed description failed: $e');
    }
  }

  void _settled() {
    _stableSilenced = {..._silenced};
    _stableNamed = {..._named};
  }
}

/// A peer's description, read once and written back so the engine can only
/// read it the same way: one direction and at most one sender id per audio
/// section. Throws [FormatException] on what an honest engine never writes
/// and [SdpSectionCapExceeded] past the section cap.
class GuardedSdp {
  GuardedSdp._(this._session, this._sections, this.madeUp);

  /// Real descriptions stay under 100 KB; reading this one costs its length.
  static const maxLength = 1 << 20;

  final List<String> _session;
  final List<_Section> _sections;

  /// By section, the ids given to senders the peer did not name.
  final Map<String, int> madeUp;

  /// Audio sections not rejected.
  Set<String> get liveAudio => {
        for (final s in _sections)
          if (s.audio && s.live) s.mid!,
      };

  /// Those the peer may send on.
  Set<String> get sendingAudio => {
        for (final s in _sections)
          if (s.audio && s.live && s.sends) s.mid!,
      };

  /// [madeUp] are the ids an earlier description of the connection was given;
  /// with [trackTag] each audio section states a track id of its own.
  static GuardedSdp read(String sdp,
      {Map<String, int> madeUp = const {}, String? trackTag}) {
    if (sdp.length > maxLength) {
      throw FormatException('description of ${sdp.length} characters');
    }
    checkSdpSections(sdp);
    final lines = sdp.split('\n');
    if (lines.last.isEmpty) lines.removeLast();
    final session = <String>[];
    final sections = <_Section>[];
    for (var line in lines) {
      if (line.endsWith('\r')) line = line.substring(0, line.length - 1);
      if (line.isEmpty || line.contains(_control)) {
        throw const FormatException('malformed description line');
      }
      if (line.startsWith('m=')) {
        sections.add(_Section(line));
      } else if (sections.isEmpty) {
        // Ours reads a direction per section only, so the engine gets no other.
        if (_directionOf(line) == null) session.add(line);
      } else {
        sections.last.add(line);
      }
    }
    final mids = <String>{};
    final used = <String, int>{};
    for (final s in sections) {
      final mid = s.mid;
      if (mid == null) {
        if (s.audio && s.live) {
          throw const FormatException('audio section without a mid');
        }
      } else if (!mids.add(mid)) {
        throw const FormatException('two sections share a mid');
      }
      if (trackTag != null && s.audio && mid != null) {
        s.trackId = '$trackTag-$mid';
      }
      if (!s.live || !s.sends || s.keepsSenders) continue;
      s.senderId = s.firstSender;
      if (s.senderId != null) continue;
      s.senderId = madeUp[mid] ?? 1 + _random.nextInt(0xffffffff);
      if (mid != null) used[mid] = s.senderId!;
    }
    return GuardedSdp._(session, sections, used);
  }

  /// The description; the audio sections in [unnamed] name no sender.
  String write({Set<String> unnamed = const {}}) {
    final out = StringBuffer();
    for (final line in _session) {
      out.write('$line\r\n');
    }
    for (final s in _sections) {
      for (final line in s.lines) {
        out.write('$line\r\n');
      }
      final id = s.senderId;
      if (id != null && !(s.audio && unnamed.contains(s.mid))) {
        out.write('a=ssrc:$id cname:hollow\r\n');
      }
    }
    return out.toString();
  }

  static final _control = RegExp(r'[\x00-\x1f\x7f]');
  static final _random = math.Random.secure();
}

const _directions = ['sendrecv', 'sendonly', 'recvonly', 'inactive'];

String? _directionOf(String line) {
  for (final d in _directions) {
    if (sdpHasAttribute(line, d)) return d;
  }
  return null;
}

class _Section {
  _Section(String mLine) {
    final m = _media.firstMatch(mLine);
    if (m == null) throw const FormatException('malformed media section');
    audio = m.group(1) == 'audio';
    video = m.group(1) == 'video';
    _port = int.parse(m.group(2)!);
    _lines.add(mLine);
  }

  /// The engine takes a port for 0 by its text, so `00` is no port here.
  static final _media = RegExp(
      r'^m=(audio|video|application) (0|[1-9]\d{0,4})(?:/\d{1,5})? \S+ \S');
  static final _midLine = RegExp(r'^a=mid:([!-~]{1,64})$');
  static final _msidLine = RegExp(r'^a=msid:(\S+)(?: |$)');
  static final _senderLine = RegExp(r'^a=ssrc:(\d{1,10})(?: |$)');

  late final bool audio, video;
  late final int _port;
  String? mid;
  final List<String> _lines = [];
  final List<String> _senders = [];
  int? _directionAt;
  bool _bundleOnly = false;
  String _direction = _directions.first;

  /// The id written for this section's sender, if we write it.
  int? senderId;

  /// The track id written in place of the peer's.
  String? trackId;

  bool get live => _port != 0 || _bundleOnly;
  bool get sends => _direction == 'sendrecv' || _direction == 'sendonly';

  void add(String line) {
    final direction = _directionOf(line);
    if (direction != null) {
      // The engine takes the last one.
      _direction = direction;
      if (_directionAt == null) {
        _directionAt = _lines.length;
        _lines.add('');
      }
    } else if (line.startsWith('a=ssrc')) {
      _senders.add(line);
    } else {
      if (sdpHasAttribute(line, 'mid')) {
        final m = _midLine.firstMatch(line);
        if (m == null || mid != null) {
          throw const FormatException('malformed mid');
        }
        mid = m.group(1);
      }
      if (audio &&
          sdpHasAttribute(line, 'msid') &&
          !_msidLine.hasMatch(line)) {
        throw const FormatException('malformed msid');
      }
      if (sdpHasAttribute(line, 'bundle-only')) _bundleOnly = true;
      _lines.add(line);
    }
  }

  /// The ids named, 0 (the engine's "no id") for one that is none.
  Iterable<int> get _ids => _senders
      .where((l) => l.startsWith('a=ssrc:'))
      .map((l) => int.tryParse(_senderLine.firstMatch(l)?.group(1) ?? '') ?? 0)
      .map((id) => id <= 0xffffffff ? id : 0);

  /// Whether the peer's own sender lines go through: never an audio section's,
  /// and a camera's (its retransmissions name a second id) only when each is
  /// an id.
  bool get keepsSenders =>
      !audio &&
      (!video || !live || !sends || (_ids.isNotEmpty && !_ids.contains(0)));

  /// The one id an audio section is held to; null when it names none.
  int? get firstSender =>
      audio ? _ids.where((id) => id != 0).firstOrNull : null;

  Iterable<String> get lines sync* {
    final keeps = keepsSenders;
    for (var i = 0; i < _lines.length; i++) {
      final line = i == _directionAt ? 'a=$_direction' : _lines[i];
      // Layers named by rid are senders without an id.
      if (!keeps &&
          (sdpHasAttribute(line, 'rid') ||
              sdpHasAttribute(line, 'simulcast'))) {
        continue;
      }
      if (trackId != null && sdpHasAttribute(line, 'msid')) {
        yield 'a=msid:${_msidLine.firstMatch(line)!.group(1)} $trackId';
        continue;
      }
      yield line;
    }
    if (_directionAt == null && (audio || video)) yield 'a=$_direction';
    if (keeps) yield* _senders;
  }
}
