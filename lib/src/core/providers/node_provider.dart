import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/node_status.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/service_providers.dart';
import 'package:hollow/src/core/services/push_notification_service.dart';
import 'package:hollow/src/core/services/relay_triggers.dart'
    show holdingStorageTask;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

/// Node state: status + last error.
class NodeState {
  final NodeStatus status;

  /// What failed the last start, kept whole for `friendlyError`.
  final Object? error;

  const NodeState({this.status = NodeStatus.loading, this.error});

  NodeState copyWith({NodeStatus? status, Object? error}) {
    return NodeState(
      status: status ?? this.status,
      error: error,
    );
  }
}

class NodeNotifier extends Notifier<NodeState> {
  @override
  NodeState build() => const NodeState();

  /// Start the libp2p node and begin event polling.
  Future<void> start() async {
    state = state.copyWith(status: NodeStatus.starting, error: null);
    try {
      final networkService = ref.read(networkServiceProvider);
      // The start can run a one-time database rebuild: never frozen half done.
      final peerId = await holdingStorageTask(networkService.startNode);

      final identity = ref.read(identityProvider.notifier);
      identity.state = identity.state.copyWith(peerId: peerId);

      state = state.copyWith(status: NodeStatus.connected);

      // Reset stale file paths (marked complete but missing on disk); cleared
      // entries are re-fetched by the viewport sweep when they scroll into view.
      try {
        final resetCount = await storage_api.resetStaleFiles();
        if (resetCount > 0) {
          debugPrint('[HOLLOW] Reset $resetCount stale file paths for re-download');
        }
      } catch (e) {
        debugPrint('[HOLLOW] Failed to reset stale files: $e');
      }

      final events = ref.read(eventStreamProvider.notifier);
      // Before this node reports anything about a send of its own.
      await events.settleInterruptedSends().catchError((Object e) {
        debugPrint('[HOLLOW] Failed to settle interrupted sends: $e');
      });
      events.start();

      // Initialize push notifications on mobile. Both guards are needed: the
      // Firebase getters throw SYNCHRONOUSLY when no Firebase app exists, and a
      // synchronous throw never reaches catchError, so it marked a live node as
      // NodeStatus.error. Push is optional; the node is not.
      if (Platform.isAndroid || Platform.isIOS) {
        try {
          PushNotificationService().initialize().catchError((e) {
            debugPrint('[HOLLOW] Push notification init failed: $e');
          });
        } catch (e) {
          debugPrint('[HOLLOW] Push notification init failed: $e');
        }
      }
    } catch (e) {
      debugPrint('[HOLLOW] Node start error: $e');
      state = state.copyWith(status: NodeStatus.error, error: e);
    }
  }

  /// Stop the node and event polling.
  Future<void> stop() async {
    ref.read(eventStreamProvider.notifier).stop();
    try {
      await ref.read(networkServiceProvider).stopNode();
    } catch (e) {
      debugPrint('[HOLLOW] Node stop error: $e');
    }
    state = state.copyWith(status: NodeStatus.loading);
  }

  /// Clear error state.
  void clearError() {
    state = state.copyWith(error: null);
  }
}

final nodeProvider =
    NotifierProvider<NodeNotifier, NodeState>(NodeNotifier.new);
