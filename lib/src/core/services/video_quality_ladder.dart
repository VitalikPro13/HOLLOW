/// Outbound video quality ladder: what to send when the uplink cannot carry
/// full quality, so that the voice never pays for the picture.
///
/// Call cameras used to be added with a bare `pc.addTrack`, no
/// `sendEncodings` at all, which left the encoder probing upward into a link
/// that could not take it; the resulting loss starved the ICE consent checks
/// sharing that uplink until the transport read as dead. The picture did not
/// degrade under load, it took the call down with it.
///
/// Video is the compressible part of a call and voice is not, so the ladder
/// always has somewhere further to fall, ending at [VideoRung.paused] where
/// the camera stops sending and the call carries on as audio. libwebrtc
/// adapts on its own, but only against the ceiling it was given; naming the
/// rungs buys a ceiling that never probes into congestion, a floor that gets
/// out of audio's way, and a quality level the UI and the resilience tracker
/// can both read.
///
/// Pure: no peer connection, no timers, no I/O. The lanes own the sampling and
/// the `setParameters` call.
library;

import 'dart:math' as math;

import 'package:flutter/foundation.dart';

/// One rung of the outbound video ladder.
@immutable
class VideoRung {
  /// Short label for logs and the quality chip. Reaches the UI, so sentence
  /// case and no em dashes.
  final String label;

  /// `scaleResolutionDownBy` for the sender's encoding. 1.0 keeps the capture
  /// resolution; 2.0 halves each dimension.
  final double scaleDownBy;

  /// Ceiling for `maxBitrate`, in bits per second. Zero means send nothing,
  /// which only [paused] uses.
  final int maxBitrateBps;

  /// Ceiling for `maxFramerate`. Dropping frame rate before resolution keeps
  /// faces legible, which is what a call is for; the share lane trades the
  /// other way for text.
  final int maxFramerate;

  const VideoRung({
    required this.label,
    required this.scaleDownBy,
    required this.maxBitrateBps,
    required this.maxFramerate,
  });

  /// The bottom of every ladder: the camera stops sending. The transceiver,
  /// the SFrame cryptor and the m-line all stay, so coming back up is a
  /// `setParameters`, not a renegotiation.
  static const paused = VideoRung(
    label: 'Video paused',
    scaleDownBy: 4.0,
    maxBitrateBps: 0,
    maxFramerate: 1,
  );

  bool get isPaused => maxBitrateBps == 0;

  @override
  bool operator ==(Object other) =>
      other is VideoRung &&
      other.label == label &&
      other.scaleDownBy == scaleDownBy &&
      other.maxBitrateBps == maxBitrateBps &&
      other.maxFramerate == maxFramerate;

  @override
  int get hashCode =>
      Object.hash(label, scaleDownBy, maxBitrateBps, maxFramerate);
}

/// The camera ladder for calls and the voice mesh, anchored to the 640x480@30
/// capture the call lane requests so every step down is a real reduction and
/// not a cap the encoder was already under.
const List<VideoRung> kCameraLadder = <VideoRung>[
  VideoRung(
      label: 'Full quality',
      scaleDownBy: 1.0,
      maxBitrateBps: 700000,
      maxFramerate: 30),
  VideoRung(
      label: 'Reduced', scaleDownBy: 1.5, maxBitrateBps: 380000, maxFramerate: 24),
  VideoRung(
      label: 'Low', scaleDownBy: 2.0, maxBitrateBps: 180000, maxFramerate: 20),
  VideoRung(
      label: 'Minimum', scaleDownBy: 4.0, maxBitrateBps: 80000, maxFramerate: 12),
  VideoRung.paused,
];

/// One stats observation of our own outbound video.
@immutable
class VideoSendSample {
  /// Fraction of our packets the RECEIVER reported lost, 0..1. From
  /// `remote-inbound-rtp`, so it is the far end's verdict on our uplink
  /// rather than our own optimistic guess.
  final double fractionLost;

  /// The transport's estimate of what our uplink can carry, in bits per
  /// second. Null is normal for the first few seconds and on some platforms
  /// indefinitely, so it means "no opinion", never zero.
  final int? availableOutgoingBps;

  final double? roundTripMs;

  const VideoSendSample({
    required this.fractionLost,
    this.availableOutgoingBps,
    this.roundTripMs,
  });
}

/// How many consecutive samples justify a move. Asymmetric on purpose:
/// falling is quick because the user is already suffering, climbing is slow
/// because a premature climb re-creates the congestion we just escaped.
const int _dropStreak = 2;
const int _raiseStreak = 6;

/// Loss at or above this skips a rung: at a quarter of the packets gone the
/// picture is unwatchable and a polite single step just spends another
/// sampling interval in the same state.
const double _severeLoss = 0.25;

const double _badLoss = 0.10;

const double _goodLoss = 0.02;

/// Round trip time above which a sample counts as bad regardless of loss:
/// a link this deep into its buffers is about to start dropping.
const double _badRttMs = 400;

/// Clean samples a step taken on trial has to hold before it counts as
/// something the link can carry.
const int _proofSamples = 5;

/// Samples the uplink estimate gets to follow a step up: it trails what is
/// sent, so right after the step it still describes the old rung.
const int _estimateLag = 2;

/// The longest wait between two trial steps, about three minutes.
const int _maxTrialWait = 96;

/// Decides which rung of [ladder] the sender should be on. Feed it one
/// [VideoSendSample] per sampling interval, about two seconds.
class VideoLadderGovernor {
  VideoLadderGovernor({
    List<VideoRung> ladder = kCameraLadder,
    this.startBps,
  }) : _ladder = ladder {
    _index = _startIndex;
    _provenBps = rung.maxBitrateBps;
  }

  /// Where a fresh sender starts, and the line above which it may climb
  /// without proven headroom. Null starts at the top and never climbs so.
  ///
  /// The engine's uplink estimate stays near what is being sent, so a sender
  /// waiting for headroom to a much bigger rung could wait for the whole call.
  /// Above this line a clean run earns a step on trial: one bad sample takes
  /// it back, and each failure doubles the wait for the next.
  final int? startBps;

  List<VideoRung> _ladder;
  List<VideoRung> get ladder => _ladder;

  late int _index;
  int _bad = 0;
  int _good = 0;

  /// Samples without loss in a row, headroom proven or not.
  int _clean = 0;

  /// Clean samples a trial step has to wait for.
  int _trialWait = _raiseStreak;

  /// The bitrate a trial step came from; null when none is open.
  int? _trialFromBps;
  int _trialAge = 0;
  int _trialClean = 0;

  /// The highest bitrate this link has carried on the current ladder.
  late int _provenBps;

  int get index => _index;
  VideoRung get rung => _ladder[_index];

  /// True while the sender is below what this link has already carried. Drives
  /// the "unstable connection" flair, so the user is told why the picture went
  /// soft instead of being left to wonder. A slow start, a failed trial step
  /// and a ladder capped for a full room are not the link getting worse.
  bool get isDegraded => rung.maxBitrateBps < _provenBps;

  /// True when video has been given up entirely to protect the audio.
  bool get isPaused => rung.isPaused;

  /// Observes one sample. True when the rung changed and the caller should
  /// apply [rung] to the sender.
  bool observe(VideoSendSample sample) {
    final verdict = _classify(sample);
    if (_trialFromBps != null) _trialAge++;

    switch (verdict) {
      case _Verdict.severe:
        _forgetStreaks();
        _trialFromBps = null;
        return _fallTo(_index + 2);
      case _Verdict.bad:
        _good = 0;
        _clean = 0;
        final trialFrom = _trialFromBps;
        if (trialFrom != null) {
          _trialFromBps = null;
          return _fallTo(_indexFor(trialFrom));
        }
        _bad++;
        if (_bad >= _dropStreak) {
          _bad = 0;
          return _fallTo(_index + 1);
        }
        return false;
      case _Verdict.good:
        _bad = 0;
        _good++;
        _noteClean();
        if (_good >= _raiseStreak) {
          _good = 0;
          final climbed = _moveTo(_index - 1);
          if (climbed) {
            _clean = 0;
            _provenBps = math.max(_provenBps, rung.maxBitrateBps);
          }
          return climbed;
        }
        return false;
      case _Verdict.unproven:
        _good = 0;
        _noteClean();
        // A long clean run forgives a lone bad sample, or two of them minutes
        // apart would cost a rung.
        if (_clean >= _raiseStreak) _bad = 0;
        return _tryStep();
      case _Verdict.neutral:
        // The grey band clears the climb streak, which has to be earned by a
        // clean run, but deliberately does NOT forgive a pending bad sample:
        // forgiving one made a link alternating bad and grey cancel itself
        // out and hold full quality forever.
        _good = 0;
        _clean = 0;
        return false;
    }
  }

  void _noteClean() {
    _clean++;
    if (_trialFromBps == null) return;
    _trialClean++;
    if (_trialClean < _proofSamples) return;
    _trialFromBps = null;
    _provenBps = math.max(_provenBps, rung.maxBitrateBps);
  }

  /// Whether the rung above may be taken on trial: only above [startBps].
  bool get _mayTry {
    final start = startBps;
    return start != null &&
        _index > 0 &&
        _ladder[_index - 1].maxBitrateBps > start;
  }

  bool _tryStep() {
    if (!_mayTry || _trialFromBps != null || _clean < _trialWait) return false;
    _trialFromBps = rung.maxBitrateBps;
    _trialAge = 0;
    _trialClean = 0;
    _good = 0;
    _clean = 0;
    return _moveTo(_index - 1);
  }

  /// Swaps the ladder under a running sender: somebody joined or left, or the
  /// camera gave another size. True when [rung] changed and has to be applied.
  ///
  /// The place is kept by BITRATE, never by index: that is what the link was
  /// measured at. A collapse stays one, and comes back to the same bitrate.
  bool setLadder(List<VideoRung> next) {
    if (listEquals(next, _ladder)) return false;
    final was = rung;
    _ladder = next;
    _index = _indexFor(was.maxBitrateBps);
    int kept(int bps) => next[_indexFor(bps)].maxBitrateBps;
    _provenBps = kept(_provenBps);
    final collapsedFrom = _collapsedFromBps;
    if (collapsedFrom != null) _collapsedFromBps = kept(collapsedFrom);
    final trialFrom = _trialFromBps;
    if (trialFrom != null) {
      _trialFromBps =
          kept(trialFrom) < rung.maxBitrateBps ? kept(trialFrom) : null;
    }
    _good = 0;
    _clean = 0;
    if (rung.maxBitrateBps != was.maxBitrateBps) _bad = 0;
    return rung != was;
  }

  /// The bitrate the ladder stood at on [collapse], so the climb back is not
  /// re-earned from scratch.
  int? _collapsedFromBps;

  /// True while video is withheld for the transport's sake rather than
  /// measured down to here.
  bool get isCollapsed => _collapsedFromBps != null;

  /// Drops straight to the bottom rung, for the moment a link starts lapsing:
  /// spending the uplink on video while the transport is failing its consent
  /// checks is the one certain way to keep it failing.
  bool collapse() {
    _forgetStreaks();
    _collapsedFromBps ??= _trialFromBps ?? rung.maxBitrateBps;
    _trialFromBps = null;
    return _moveTo(_ladder.length - 1);
  }

  /// Undoes a [collapse], returning to the rung the ladder had genuinely
  /// earned before the lapse.
  ///
  /// NOT [restore]: a two second stutter says nothing new about a link already
  /// measured down to "Low", and jumping back to full quality would re-create
  /// the congestion. Climbing further is left to the normal streak rules.
  bool releaseCollapse() {
    final from = _collapsedFromBps;
    if (from == null) return false;
    _collapsedFromBps = null;
    _forgetStreaks();
    return _moveTo(_indexFor(from));
  }

  /// Resets to the start: full quality, or [startBps]. For a recovered lapse
  /// or a fresh sender: the new path deserves to be measured, not to inherit
  /// the old one's verdict.
  bool restore() {
    _forgetStreaks();
    _collapsedFromBps = null;
    _trialFromBps = null;
    _trialWait = _raiseStreak;
    final moved = _moveTo(_startIndex);
    _provenBps = rung.maxBitrateBps;
    return moved;
  }

  void _forgetStreaks() {
    _bad = 0;
    _good = 0;
    _clean = 0;
  }

  _Verdict _classify(VideoSendSample s) {
    if (s.fractionLost >= _severeLoss) return _Verdict.severe;

    final rtt = s.roundTripMs;
    if (s.fractionLost >= _badLoss || (rtt != null && rtt >= _badRttMs)) {
      return _Verdict.bad;
    }

    final available = s.availableOutgoingBps;
    final estimateTrails = _trialFromBps != null && _trialAge < _estimateLag;
    if (available != null && !estimateTrails) {
      // Below 70% of what this rung asks for, the encoder is being squeezed
      // and the next sample's loss is already written.
      if (available < (rung.maxBitrateBps * 0.7).round()) return _Verdict.bad;
      // Climbing needs headroom for the rung ABOVE this one, with margin, or
      // we step up into exactly the ceiling we just fell through.
      if (_index > 0 && s.fractionLost <= _goodLoss) {
        final target = _ladder[_index - 1].maxBitrateBps;
        if (available >= (target * 1.4).round()) return _Verdict.good;
        return _mayTry ? _Verdict.unproven : _Verdict.neutral;
      }
    }

    if (s.fractionLost <= _goodLoss) {
      return _mayTry ? _Verdict.unproven : _Verdict.good;
    }
    return _Verdict.neutral;
  }

  int get _startIndex => startBps == null ? 0 : _indexFor(startBps!);

  /// The first rung asking for no more than [bps].
  int _indexFor(int bps) {
    final i = _ladder.indexWhere((r) => r.maxBitrateBps <= bps);
    return i < 0 ? _ladder.length - 1 : i;
  }

  bool _fallTo(int target) {
    _trialWait = math.min(_trialWait * 2, _maxTrialWait);
    return _moveTo(target);
  }

  bool _moveTo(int target) {
    final clamped = target.clamp(0, _ladder.length - 1);
    if (clamped == _index) return false;
    _index = clamped;
    return true;
  }
}

enum _Verdict {
  good,

  /// No loss, but nothing says the rung above would fit.
  unproven,
  neutral,
  bad,
  severe,
}
