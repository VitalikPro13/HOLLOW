import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/android_platform.dart';
import 'package:hollow/src/core/providers/call_provider.dart';

/// The call Android hangs up from Rust when this engine dies with it: the one
/// [CallNotifier.endCall] would end, addressed the same way.
typedef HangUpTarget = ({String peer, String callId});

/// A call ringing IN is never ended from here: it rings on every device of
/// ours, and an end would stop it on the others too (one call per identity).
HangUpTarget? hangUpTargetOf(CallState call) {
  final peer = call.peerId;
  final callId = call.callId;
  if (call.status == CallStatus.idle || peer == null || callId == null) {
    return null;
  }
  if (call.status == CallStatus.ringing &&
      call.direction == CallDirection.incoming) {
    return null;
  }
  return (peer: peer, callId: callId);
}

/// Keeps MainActivity's hang-up target on the live DM call (Android only; the
/// shell mounts it). Sends only changes.
ProviderSubscription<CallState> mirrorHangUpTarget(
  ProviderContainer container, {
  Future<void> Function(String? peer, String? callId) send =
      setAndroidHangUpTarget,
}) {
  HangUpTarget? last;
  return container.listen<CallState>(callProvider, (_, next) {
    final target = hangUpTargetOf(next);
    if (target == last) return;
    last = target;
    send(target?.peer, target?.callId).catchError((_) {});
  }, fireImmediately: true);
}
