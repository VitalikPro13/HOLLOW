import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/pending_join_info.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart' show ProviderRead;
import 'package:hollow/src/core/services/pending_join_ffi.dart'
    show listPendingJoins;
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/shell/mobile_nav.dart'
    show MobileTab, mobileTabProvider;

/// Every parked join we are holding, keyed by server id.
///
/// A synchronous [Notifier] loaded once from `HollowShell._bootstrap` AFTER the
/// node starts: the strip watches it on the first frame (issue #58).
class PendingJoinsNotifier extends Notifier<Map<String, PendingJoinInfo>> {
  @override
  Map<String, PendingJoinInfo> build() {
    ref.onDispose(() {
      for (final cap in _caps.values) {
        cap.cancel();
      }
    });
    return const {};
  }

  final Map<String, Timer> _caps = {};

  /// Reads the persisted rows. Call from `_bootstrap` after `startNode`.
  ///
  /// A failure leaves whatever tiles the saved strip layout restored.
  Future<void> load() async {
    try {
      final rows = await listPendingJoins();
      state = {for (final row in rows) row.serverId: row};
      _syncStrip();
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load pending joins: $e');
    }
  }

  /// The person tapped Join: the row shows at once, and Rust's answer replaces it
  /// (the server, a parked or declined row). A row Rust already holds stays.
  void joining(String serverId) {
    if (state.containsKey(serverId)) return;
    state = {
      ...state,
      serverId: PendingJoinInfo(
        serverId: serverId,
        requestedAt: DateTime.now().millisecondsSinceEpoch,
        state: PendingJoinInfo.stateJoining,
      ),
    };
    _syncStrip();
    // Rust parks an unanswered join after 15 s; this only clears a row nothing
    // answered at all (the node stopped, the request never left).
    _caps[serverId]?.cancel();
    _caps[serverId] = Timer(joiningCap, () {
      _caps.remove(serverId);
      endJoining(serverId);
    });
  }

  static const joiningCap = Duration(seconds: 30);

  /// The join we were showing as joining did not start or was refused outright.
  void endJoining(String serverId) {
    if (state[serverId]?.isJoining ?? false) remove(serverId);
  }

  /// Rust parked a join we just made.
  void park(String serverId) {
    _caps.remove(serverId)?.cancel();
    final existing = state[serverId];
    state = {
      ...state,
      serverId: PendingJoinInfo(
        serverId: serverId,
        requestedAt:
            existing?.requestedAt ?? DateTime.now().millisecondsSinceEpoch,
      ),
    };
    _syncStrip();
  }

  /// A member answered, and the answer was no.
  void markRejected(String serverId, String reason) {
    _caps.remove(serverId)?.cancel();
    final existing = state[serverId];
    state = {
      ...state,
      serverId: (existing ??
              PendingJoinInfo(
                serverId: serverId,
                requestedAt: DateTime.now().millisecondsSinceEpoch,
              ))
          .copyWith(state: PendingJoinInfo.stateRejected, reason: reason),
    };
    _syncStrip();
  }

  /// Back to pending after "Request again": a new nonce, no stale reason.
  void markRequestedAgain(String serverId) {
    _caps.remove(serverId)?.cancel();
    state = {
      ...state,
      serverId: PendingJoinInfo(
        serverId: serverId,
        requestedAt: DateTime.now().millisecondsSinceEpoch,
      ),
    };
    _syncStrip();
  }

  /// The join completed, was discarded, or the row went away.
  void remove(String serverId) {
    _caps.remove(serverId)?.cancel();
    if (!state.containsKey(serverId)) return;
    final next = Map<String, PendingJoinInfo>.from(state)..remove(serverId);
    state = next;
    _syncStrip();
  }

  /// The strip is a VIEW of this map: one mutation path, and it is here.
  void _syncStrip() {
    ref.read(serverStripLayoutProvider.notifier).setPendingJoins(state.keys.toSet());
  }
}

final pendingJoinsProvider =
    NotifierProvider<PendingJoinsNotifier, Map<String, PendingJoinInfo>>(
  PendingJoinsNotifier.new,
);

/// Servers we were admitted to whose MLS group has not formed yet.
///
/// Between `admitted` and `ready` the server is real and listed, but a member
/// still has to be online with us once to add our leaf. RAM only.
class AwaitingSetupNotifier extends Notifier<Set<String>> {
  @override
  Set<String> build() => const {};

  void add(String serverId) {
    if (state.contains(serverId)) return;
    state = {...state, serverId};
  }

  void remove(String serverId) {
    if (!state.contains(serverId)) return;
    state = state.where((id) => id != serverId).toSet();
  }
}

final awaitingSetupProvider =
    NotifierProvider<AwaitingSetupNotifier, Set<String>>(
  AwaitingSetupNotifier.new,
);

/// The `state` values `NetworkEvent_PendingJoinUpdated` carries.
const String kPendingJoinRejected = 'rejected';
const String kPendingJoinAdmitted = 'admitted';
const String kPendingJoinReady = 'ready';
const String kPendingJoinDiscarded = 'discarded';

/// `NetworkEvent_ServerJoinParked`: nobody was online to answer, so Rust is
/// holding the request. This is NOT a failure and must never read as one.
void onServerJoinParked(Ref ref, String serverId) {
  debugPrint('[HOLLOW] Server join parked: $serverId');
  ref.read(pendingJoinsProvider.notifier).park(serverId);
  _toast(
    'Nobody from this server is online. You will be added when a member '
    'returns',
    HollowToastType.info,
  );
}

/// `NetworkEvent_PendingJoinUpdated`.
void onPendingJoinUpdated(
    Ref ref, String serverId, String state, String reason) {
  debugPrint('[HOLLOW] Pending join $serverId: $state $reason');
  switch (state) {
    case kPendingJoinRejected:
      ref.read(pendingJoinsProvider.notifier).markRejected(serverId, reason);
      _toast(
        'Join request declined: ${pendingJoinReasonText(reason)}',
        HollowToastType.error,
      );
    case kPendingJoinAdmitted:
      // Fires just BEFORE ServerJoined: the row goes, and the flair takes over
      // until a member has been online with us long enough to add our leaf.
      ref.read(pendingJoinsProvider.notifier).remove(serverId);
      ref.read(awaitingSetupProvider.notifier).add(serverId);
    case kPendingJoinReady:
      ref.read(awaitingSetupProvider.notifier).remove(serverId);
    case kPendingJoinDiscarded:
      ref.read(pendingJoinsProvider.notifier).remove(serverId);
  }
}

void _toast(String message, HollowToastType type) {
  final overlay = hollowNavigatorKey.currentState?.overlay;
  final context = overlay?.context;
  if (overlay == null || context == null || !context.mounted) return;
  HollowToast.show(context, message, type: type, overlayState: overlay);
}

/// Stands in for Rust's `join_server` in widget tests.
@visibleForTesting
Future<void> Function(String serverId)? debugJoinServer;

/// A join the person asked for from an invite (the chat card, a link, a paste):
/// the "Joining server..." row shows from the tap, a phone lands on its Servers
/// tab, and Rust's answer replaces the row. Rethrows when the join cannot start.
Future<void> joinServerFromInvite(
  ProviderRead read, {
  required String serverId,
  String? ownerPin,
  String? joinKey,
}) async {
  read(pendingJoinsProvider.notifier).joining(serverId);
  // The desktop shell never reads it.
  read(mobileTabProvider.notifier).state = MobileTab.servers;
  try {
    final seam = debugJoinServer;
    if (seam != null) {
      await seam(serverId);
    } else {
      await crdt_api.joinServer(
          serverId: serverId,
          nsfwConfirmed: false,
          ownerPin: ownerPin,
          joinKey: joinKey);
    }
  } catch (_) {
    read(pendingJoinsProvider.notifier).endJoining(serverId);
    rethrow;
  }
}
