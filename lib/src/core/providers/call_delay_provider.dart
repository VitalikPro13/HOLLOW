import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../services/call_delay.dart';

export '../services/call_delay.dart'
    show NetworkDelay, DelayEstimate, DelayLevel, estimateDelay, CaptureChainDelay;

/// The DM call leg's network delay. Kept off CallState for the reason the
/// route is: a `copyWith` there rebuilds every call surface.
final callNetworkDelayProvider =
    NotifierProvider<NetworkDelayNotifier, NetworkDelay?>(
        NetworkDelayNotifier.new);

class NetworkDelayNotifier extends Notifier<NetworkDelay?> {
  @override
  NetworkDelay? build() => null;

  void set(NetworkDelay? delay) {
    if (state != delay) state = delay;
  }

  void clear() => set(null);
}

/// Each voice-room leg's network delay, keyed by the DEVICE id the mesh
/// connects to.
final vcNetworkDelayProvider =
    NotifierProvider<NetworkDelayMapNotifier, Map<String, NetworkDelay>>(
        NetworkDelayMapNotifier.new);

class NetworkDelayMapNotifier extends Notifier<Map<String, NetworkDelay>> {
  @override
  Map<String, NetworkDelay> build() => const {};

  /// Null forgets [peerId].
  void setFor(String peerId, NetworkDelay? delay) {
    if (state[peerId] == delay) return;
    if (delay == null) {
      state = {...state}..remove(peerId);
    } else {
      state = {...state, peerId: delay};
    }
  }

  void clear() {
    if (state.isNotEmpty) state = const {};
  }
}

/// Our capture chain's own delay in ms, null while the capture port has not
/// reported one.
final captureChainDelayProvider = Provider<double?>((ref) {
  final source = CaptureChainDelay.ms;
  void changed() => ref.invalidateSelf();
  source.addListener(changed);
  ref.onDispose(() => source.removeListener(changed));
  return source.value;
});

/// The platform whose sound path the allowance describes; a provider so
/// tests can pick one.
final delayPlatformProvider =
    Provider<TargetPlatform>((_) => defaultTargetPlatform);

/// The DM call's estimated mouth-to-ear delay, null until its round trip is
/// measured.
final callDelayEstimateProvider = Provider<DelayEstimate?>((ref) =>
    estimateDelay(
      ref.watch(callNetworkDelayProvider),
      chainMs: ref.watch(captureChainDelayProvider),
      platform: ref.watch(delayPlatformProvider),
    ));
