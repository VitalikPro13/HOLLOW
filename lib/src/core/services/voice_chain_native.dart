import 'package:flutter/foundation.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

import '../voice/voice_chain_settings.dart';

/// The native voice chain as both call services see it: one process-global
/// chain in the capture post-processor (hollow_core's Rust implementation),
/// driven by one settings JSON.
abstract final class VoiceChainNative {
  /// Sends [settings] to the native chain. Every capture start sends them (the
  /// first one creates the chain in the background) and every change does.
  static Future<bool> apply(VoiceChainSettings settings) =>
      Helper.setVoiceChain(settings.toNativeJson());

  /// How long a capture start waits for a chain still loading before it
  /// opens the mic with WebRTC's own noise suppression instead. A first
  /// create in a process measured 63 ms (PC) to 500 ms (a busy M4); later
  /// ones take about 1 ms.
  static const readyBound = Duration(milliseconds: 1500);
  @visibleForTesting
  static Duration? debugReadyBound;

  /// A getCaptureLevel reading once the chain left `loading`, or the last
  /// one when [readyBound] ran out first: a capture never opens on a chain
  /// that has not started, so no call begins with its first words raw.
  static Future<Map<String, dynamic>> settledLevel() async {
    final until = DateTime.now().add(debugReadyBound ?? readyBound);
    while (true) {
      final level = await Helper.getCaptureLevel();
      if (!stillLoading(level) || !DateTime.now().isBefore(until)) {
        return level;
      }
      await Future<void>.delayed(const Duration(milliseconds: 20));
    }
  }

  /// Whether the reading says the chain is still being created.
  static bool stillLoading(Map<String, dynamic> level) =>
      voiceOf(level)?['state'] == 'loading';

  /// The chain's own state from a getCaptureLevel reading: its `voice` map,
  /// or null when the plugin sent none.
  static Map<String, dynamic>? voiceOf(Map<String, dynamic> level) {
    final v = level['voice'];
    return v is Map ? v.map((k, x) => MapEntry(k.toString(), x)) : null;
  }

  /// Whether the chain's noise suppression cannot run here although asked
  /// for: no chain readout at all, no chain in hollow_core, a create that
  /// failed, a handle Rust gave up on, a chain running with no engine, or one
  /// that reads ready while its frames never reach Rust (the last frame
  /// answered rc 3 or 4, or capture flows and Rust counted none). WebRTC's
  /// own noise suppression then has to cover the call, which must never sit
  /// with none. A chain still loading is not down (it is judged again).
  static bool noiseSuppressionDown(Map<String, dynamic> level) {
    final voice = voiceOf(level);
    if (voice == null) return true;
    final rc = voice['rc'];
    if (rc == 3 || rc == 4) return true;
    switch (voice['state']) {
      case 'failed':
      case 'unavailable':
      case 'bypassed':
        return true;
      case 'ready':
        if (voice['engine'] == 'off') return true;
        final frames = voice['frames'];
        final seen = voice['seen'];
        return frames is num &&
            frames == 0 &&
            seen is num &&
            seen >= framesBeforeJudging;
      default:
        return false;
    }
  }

  /// Frames a fresh handle is offered before "ready with no frames" counts
  /// as down (1 s of capture).
  static const framesBeforeJudging = 100;

  /// A key that changes when the chain's verdict-relevant state does: the
  /// call services log a reading only when it moved.
  static String stateKey(Map<String, dynamic> level) {
    final v = voiceOf(level);
    if (v == null) return 'none';
    final frames = v['frames'];
    return '${v['state']}/${v['engine']}/${v['fallback']}/${v['rc']}/'
        '${frames is num && frames > 0}';
  }

  /// One log line's worth of the chain's state; `frames` > 0 is the proof it
  /// ran.
  static String describe(Map<String, dynamic> level) {
    final v = voiceOf(level);
    if (v == null) return 'no voice chain readout';
    final ms = v['nsMs'];
    return 'state=${v['state']} engine=${v['engine']} '
        'fallback=${v['fallback']} frames=${v['frames']} '
        'nsMs=${ms is num ? ms.toStringAsFixed(2) : '-'} '
        'delayMs=${v['delayMs'] ?? '-'} rc=${v['rc']} '
        'skipped=${v['skipped']} seen=${v['seen']} raw=${v['raw']} '
        'rate=${level['rate']} buf=${level['bufferSize']} '
        'chainMs=${level['chainEmaMs']} gaps=${level['captureGaps']}';
  }
}

/// Re-judges the chain for a call's or session's life: 4 s after the start,
/// every 2 s while it still loads, every 15 s after, so a create that fails
/// late or a handle that panics mid-call turns WebRTC's own noise
/// suppression back on. [judge] runs one check and returns the chain's state;
/// [keepGoing] ends the watch (the session ended, or the fallback holds).
abstract final class VoiceChainWatch {
  static const first = Duration(seconds: 4);
  static const whileLoading = Duration(seconds: 2);
  static const steady = Duration(seconds: 15);

  static Future<void> run({
    required Future<String?> Function() judge,
    required bool Function() keepGoing,
    Future<void> Function(Duration) wait = _delay,
  }) async {
    var next = first;
    while (true) {
      await wait(next);
      if (!keepGoing()) return;
      final state = await judge();
      if (!keepGoing()) return;
      next = state == 'loading' ? whileLoading : steady;
    }
  }

  static Future<void> _delay(Duration d) => Future<void>.delayed(d);
}
