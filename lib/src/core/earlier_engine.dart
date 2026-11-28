import 'package:flutter/foundation.dart';
import 'package:hollow/src/core/android_platform.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

/// What a launch does about an earlier Flutter engine of this Android process
/// (`EngineExit.kt`: a launch inside the exit delay, a recreated activity).
enum EarlierEngine {
  /// None came before: the launch goes on as usual.
  none,

  /// Its node is stopped; the boot gates and this engine's node start follow.
  stoppedItsNode,

  /// Boot gates have work they cannot do beside its open identity: the
  /// process ends and the next launch runs them.
  endProcess,

  /// This engine belongs to an activity that handed its intent on and is
  /// finishing: its launch stops here, no gate and no node.
  forwarded,
}

bool _settled = false;

@visibleForTesting
void debugResetEarlierEngine() => _settled = false;

/// Run first in a launch, before any boot gate. The earlier engine's node and
/// store stay open in this process, and every gate (the wipe, a link's
/// throwaway, a link landing, a relink) spares an open identity: run beside it
/// they would do nothing, and the node would start on whatever they left (a
/// first-run link's throwaway, #123). Once per engine: a later call (another
/// shell in the same engine) never stops this engine's own node.
Future<EarlierEngine> settleEarlierEngine({
  Future<String?> Function() role = androidEngineRole,
  Future<bool> Function() gatesPending = storage_api.bootGatesPending,
  Future<void> Function() stopNode = network_api.stopNode,
}) async {
  if (_settled) return EarlierEngine.none;
  _settled = true;
  final place = await role();
  if (place == 'forwarded') return EarlierEngine.forwarded;
  if (place != 'replaces') return EarlierEngine.none;
  bool pending;
  try {
    pending = await gatesPending();
  } catch (_) {
    // Unknown counts as work: a fresh process is always safe.
    pending = true;
  }
  if (pending) return EarlierEngine.endProcess;
  debugPrint('[HOLLOW] Stopping the node an earlier screen left');
  try {
    await stopNode();
  } catch (_) {
    // None was running.
  }
  return EarlierEngine.stoppedItsNode;
}
