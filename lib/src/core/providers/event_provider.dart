import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/afk_room_provider.dart';
import 'package:hollow/src/core/providers/seat_notice_provider.dart';
import 'package:hollow/src/core/providers/sibling_call_provider.dart';
import 'package:hollow/src/core/providers/clock_skew_provider.dart';
import 'package:hollow/src/core/providers/avatar_provider.dart';
import 'package:hollow/src/core/providers/banner_provider.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart' show kNodeOfferNotificationBody;
import 'package:hollow/src/core/providers/roster_provider.dart';
import 'package:hollow/src/core/providers/showcase_assets_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/duress_provider.dart';
import 'package:hollow/src/core/providers/verified_peers_provider.dart';
import 'package:hollow/src/core/services/destroy_flow.dart';
import 'package:hollow/src/core/providers/device_link_sync_provider.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/conference_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';

import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
import 'package:hollow/src/core/providers/node_provider.dart';
import 'package:hollow/src/core/providers/owner_notice_provider.dart';
import 'package:hollow/src/core/providers/peers_provider.dart';
import 'package:hollow/src/core/providers/pending_join_provider.dart';
import 'package:hollow/src/core/services/pending_join_ffi.dart'
    show discardPendingJoin;
import 'package:hollow/src/core/providers/security_alerts_provider.dart';
import 'package:hollow/src/core/providers/selected_peer_provider.dart';
import 'package:hollow/src/core/providers/split_view_provider.dart';
import 'package:hollow/src/core/providers/avatar_frame_provider.dart';
import 'package:hollow/src/core/providers/server_avatar_anim_provider.dart';
import 'package:hollow/src/core/providers/server_avatar_provider.dart';
import 'package:hollow/src/core/providers/server_banner_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/providers/service_providers.dart';
import 'package:hollow/src/core/providers/shell_tab.dart';
import 'package:hollow/src/core/providers/profile_anim_provider.dart';
import 'package:hollow/src/core/providers/profile_background_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/storage_placement_provider.dart';
import 'package:hollow/src/core/services/keep_alive_controller.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart'
    show kFileNotSent, notSentLine;
import 'package:hollow/src/core/providers/dm_older_progress_provider.dart';
import 'package:hollow/src/core/providers/sync_progress_provider.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/core/providers/typing_provider.dart';
import 'package:hollow/src/core/providers/pinned_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/member_panel_provider.dart';
import 'package:hollow/src/core/providers/unread_marker_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/providers/hidden_channels_provider.dart';
import 'package:hollow/src/core/providers/mention_preview_provider.dart';
import 'package:hollow/src/core/providers/vault_status_provider.dart';
import 'package:hollow/src/core/providers/download_manager_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/services/push_notification_service.dart'
    as push;
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/overlay_runtime_provider.dart';
import 'package:hollow/src/core/providers/recovery_pool_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/forwarder_info_provider.dart';
import 'package:hollow/src/core/providers/ice_config_provider.dart';
import 'package:hollow/src/core/services/desktop_notification_service.dart'
    show notifLog;
import 'package:hollow/src/core/services/push_hints_cache.dart';
import 'package:hollow/src/core/services/unified_push_service.dart' show UnifiedPushController;
import 'package:hollow/src/core/providers/license_key_provider.dart';
import 'package:hollow/src/core/providers/room_budget_provider.dart';
import 'package:hollow/src/core/providers/temporary_nickname_provider.dart';
import 'package:hollow/src/core/album_notification_gate.dart';
import 'package:hollow/src/core/message_preview.dart';
import 'package:hollow/src/core/message_tokens.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/models/pending_join_info.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/api/wipe.dart' as wipe_api;
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/core/providers/device_proof_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/core/providers/relay_denial_provider.dart';
import 'package:hollow/src/ui/dialogs/friends_manager_dialog.dart'
    show handleNicknameLookupFailed, handleNicknameResolved;
import 'package:hollow/src/ui/dialogs/age_gate_dialogs.dart'
    show offerAgeGateForPhones, showAgeRestrictedJoinDialog;
import 'package:hollow/src/ui/dialogs/twitch_join_dialog.dart' show showTwitchElsewhereDialog, showTwitchJoinDialog, twitchReasonServerName, handleTwitchJoinResult, showJoinRejectedDialog, showNsfwConfirmDialog;

/// A voice channel or meeting of a server the relay now refuses cannot go on
/// through it: leave it and say why. A meeting is left through its own path at
/// any stage (seated, stepped out, waiting or joining), so it is not stranded.
@visibleForTesting
void leaveRefusedVoice(Ref ref, String serverId) {
  final key = serverId.toLowerCase();
  final meeting = key.startsWith('conf:');
  final conf = ref.read(conferenceProvider);
  final confId = conf.activeConfId;
  if (meeting && confId != null && conf.activeServerId.toLowerCase() == key) {
    ref
        .read(conferenceProvider.notifier)
        .leaveRefusedMeeting(confId)
        .catchError((_) {});
  } else {
    final voice = ref.read(voiceChannelProvider);
    if (!voice.isInVoiceChannel || voice.currentServerId?.toLowerCase() != key) {
      return;
    }
    ref.read(voiceChannelProvider.notifier).leaveChannel().catchError((_) {});
  }
  showEventToast(meeting ? kMeetingDeniedText : kServerDeniedText,
      kind: 'relay_denied_voice', id: key);
}

/// A toast raised by an event, in the root Navigator's overlay. The Navigator's own
/// context has no Overlay above it, so resolving one from it throws and the toast
/// is lost (after clearing whatever toast was showing). The log, which a person may
/// export, gets the toast's [kind] and an opaque [id] only, never the text (server
/// names, refusal reasons).
void showEventToast(String message,
    {required String kind,
    String? id,
    HollowToastType type = HollowToastType.info}) {
  final overlay = hollowNavigatorKey.currentState?.overlay;
  final overlayContext = overlay?.context;
  if (overlay == null || overlayContext == null || !overlayContext.mounted) {
    return;
  }
  if (HollowToast.lockedOut) return;
  HollowToast.show(overlayContext, message, type: type, overlayState: overlay);
  // The fleet's stray-toast gate reads this line.
  final logged = id == null ? kind : '$kind $id';
  Future.sync(() => logFromDart(message: '[HOLLOW-TOAST] $logged'))
      .catchError((_) {});
}

/// A completed join. [quiet]: a server our other device re-shared as we came back
/// (a repair, a relink, a lost database) slots in silently. [fromSibling]: one our
/// other device joined or made says so and leaves the screen where it is. Only a
/// join made on this device opens the server.
void applyServerJoined(ProviderRead read,
    {required String serverId,
    required String name,
    required bool quiet,
    required bool fromSibling}) {
  final ours = !quiet && !fromSibling;
  if (ours) handleTwitchJoinResult(success: true);
  read(serverListProvider.notifier).onServerCreated(serverId, name);
  // Order matters for a PARKED join: onServerCreated turns the pending tile
  // into the real server IN PLACE, so it must run while that tile exists.
  // Dropping the row first would append the server at the end of the strip.
  read(serverStripLayoutProvider.notifier).onServerCreated(serverId);
  // A phone that hides age-restricted servers names one only once Rust lists it:
  // what a server a sibling joined is may not be known yet.
  final gateClosed = !read(ageGateProvider).allowedHere;
  // Our own join on such a phone keeps its "Joining server..." row until then.
  final joiningRow = read(pendingJoinsProvider)[serverId]?.isJoining ?? false;
  if (!(ours && gateClosed && joiningRow)) {
    read(pendingJoinsProvider.notifier).remove(serverId);
  }
  if (quiet) return;
  if (gateClosed && !ours) return;
  showEventToast('Joined $name',
      kind: 'joined', id: serverId, type: HollowToastType.success);
  if (!ours) return;
  if (gateClosed) {
    _openOnceListed(read, serverId);
    return;
  }
  _openJoinedServer(read, serverId);
}

/// Our own join on a phone that hides age-restricted servers: opened once Rust
/// lists it (the owner's answer or a catch-up says it is not one), never before.
/// Its joining row goes then, or when the wait runs out.
void _openOnceListed(ProviderRead read, String serverId) {
  bool listedNow() {
    if (!read(serverListProvider).containsKey(serverId)) return false;
    read(pendingJoinsProvider.notifier).endJoining(serverId);
    _openJoinedServer(read, serverId);
    return true;
  }

  // The list read the join started usually lists it already.
  read(serverListProvider.notifier).onServerUpdated(serverId).then((_) {
    if (listedNow()) return;
    var tries = 0;
    Timer.periodic(const Duration(milliseconds: 500), (timer) {
      if (listedNow()) {
        timer.cancel();
      } else if (++tries >= 60) {
        timer.cancel();
        read(pendingJoinsProvider.notifier).endJoining(serverId);
      }
    });
  }).catchError((_) {});
}

void _openJoinedServer(ProviderRead read, String serverId) {
  // Close any centre tab first: a join can start while one is open (an invite
  // link), and the tab would sit on top of the server we just selected (#28).
  setShellTab(read, null);
  read(selectedServerProvider.notifier).state = serverId;
  read(selectedPeerProvider.notifier).state = null;
  read(serverSettingsOpenProvider.notifier).state = false;
  read(channelListProvider.notifier).loadForServer(serverId).then((_) async {
    await read(channelLayoutProvider.notifier).loadForServer(serverId);
    final joinedChannels = read(channelListProvider);
    if (joinedChannels.isNotEmpty) {
      read(selectedChannelProvider.notifier).state = channelToOpen(
          shownChannels(read(ageGateProvider), joinedChannels),
          read(channelLayoutProvider));
    }
  }).catchError((_) {});
}

/// Card states a real try at a storage node ends in: what it found also moves the
/// node line in a friend's profile, and our own node's in Settings, with no event
/// of its own.
const _heardFromNode = {
  FileAvailabilityState.ownNode,
  FileAvailabilityState.ownNodePending,
  FileAvailabilityState.ownNodeGone,
  FileAvailabilityState.ownNodeWaiting,
  FileAvailabilityState.ownNodeUnreachable,
  FileAvailabilityState.ownNodeChanged,
  FileAvailabilityState.node,
  FileAvailabilityState.nodePending,
  FileAvailabilityState.nodeGone,
  FileAvailabilityState.nodeWaiting,
  FileAvailabilityState.nodeUnreachable,
  FileAvailabilityState.nodeHome,
  FileAvailabilityState.nodeChanged,
};

/// Listens to the Rust event stream and dispatches to the right providers.
class EventStreamNotifier extends Notifier<bool> {
  StreamSubscription<NetworkEvent>? _subscription;
  final Map<String, Timer> _syncTimeouts = {};

  /// Message IDs already processed via ChannelMessageReceived, so a
  /// ChannelNotificationHint for the same id is not double-counted.
  final Set<String> _processedChannelMessageIds = {};

  /// When a hint counted a message id: its post landing within
  /// [hintLiveWindow] is the same live delivery and still notifies (the hint
  /// never does); a post repaired later stays silent.
  final Map<String, DateTime> _hintCountedAt = {};

  @visibleForTesting
  Duration hintLiveWindow = const Duration(seconds: 15);

  final _albumNotifications = AlbumNotificationGate();

  /// An album notification's body: its caption, else what it holds once
  /// every item's file is known, else a count.
  static String _albumText(
      String caption, int count, List<FileAttachment?> attachments) {
    final text = albumNotificationText(caption, count);
    if (text != '$count files') return text;
    if (attachments.length != count || attachments.contains(null)) return text;
    return albumPreviewText(attachments);
  }

  @override
  bool build() {
    // Safety net: release the Rust->Dart subscription and pending sync timers so
    // they can't fire into a disposed notifier. Normal teardown goes through
    // stop(); this guards the invalidate path. Does NOT touch `state` (throws).
    ref.onDispose(() {
      _subscription?.cancel();
      _subscription = null;
      for (final t in _syncTimeouts.values) {
        t.cancel();
      }
      _syncTimeouts.clear();
    });
    ref.listen(hiddenChannelsEffectsProvider, (_, _) {});
    ref.listen(afkWatchProvider, (_, _) {});
    ref.listen(seatNoticeProvider, (_, _) {});
    return false; // streaming?
  }

  /// Refresh the iOS push-hints cache (friend name + avatar) read by the
  /// Notification Service Extension. Debounced + iOS-gated inside the cache,
  /// so a cheap no-op elsewhere.
  void _refreshPushHints() {
    final friends = ref.read(friendsProvider);
    if (friends.isEmpty) return;
    PushHintsCache.scheduleWrite(friends.keys);
  }

  bool _selfNuking = false;

  /// This device lost its right to the identity: a signed destroy reached it. The wipe runs in Rust and leaves a marker, because the live
  /// node holds open SQLCipher handles and an in-process delete fails on
  /// Windows; the next launch finishes it before the node starts.
  /// Idempotent, since the event can repeat.
  Future<void> _selfNuke(String toastMessage) async {
    if (_selfNuking) return;
    _selfNuking = true;

    // The wipe runs FIRST, before anything that can throw: a toast raised before
    // it aborted _selfNuke and the device never reset. Teardown is unconditional,
    // the toast best-effort. See feedback_toast_from_nonwidget_overlaystate.
    try {
      await wipe_api.destroyLocal();
    } catch (e) {
      debugPrint('[HOLLOW] self-nuke destroy failed: $e');
    }
    await clearLocalSecretsAfterDestroy();
    // The node still holds the destroyed master in memory; stopping it here
    // ends the window in which it could answer peers as that identity.
    try {
      await notifyShutdown();
    } catch (e) {
      debugPrint('[HOLLOW] self-nuke node shutdown failed: $e');
    }

    // Best-effort toast; must NEVER abort the nuke. Insert via `overlayState:`.
    try {
      final overlay = hollowNavigatorKey.currentState?.overlay;
      // Bind the context to a local so analyzers tie the mounted guard to the
      // exact context used (S7115 / use_build_context_synchronously).
      final overlayContext = overlay?.context;
      if (overlay != null && overlayContext != null && overlayContext.mounted) {
        HollowToast.show(
          overlayContext,
          toastMessage,
          type: HollowToastType.error,
          overlayState: overlay,
        );
      }
    } catch (e) {
      debugPrint('[HOLLOW] self-nuke toast failed (non-fatal): $e');
    }

    // Relaunch via the shared waiter-script helper (app_relaunch.dart): a
    // directly-spawned copy dies against the native single-instance forwarder.
    await Future<void>.delayed(const Duration(milliseconds: 1200));
    await relaunchAfterWipe();
  }

  void start() {
    if (_subscription != null) return;
    final networkService = ref.read(networkServiceProvider);
    _subscription = networkService.watchNetworkEvents().listen(
      _dispatch,
      onError: (error) {
        debugPrint('[HOLLOW] Event stream error: $error');
      },
      onDone: () {
        debugPrint('[HOLLOW] Event stream closed');
        _subscription = null;
        state = false;
      },
    );
    state = true;
    ref.read(callPresenceSyncProvider);
    // Warm the device->identity map from the node's resolver so attribution is
    // correct before the first profile sync. The event stream can start BEFORE
    // the node hydrates its resolver, and nothing retries until a sibling
    // re-sends its list, so retry a few times to catch the node once ready.
    _warmDeviceMaps();
  }

  void _warmDeviceMaps() {
    ref.read(deviceLinkProvider.notifier).refresh();
    ref.read(deviceLabelProvider.notifier).refresh();
    // Cheap idempotent re-pull, in case the resolver wasn't hydrated yet.
    for (final ms in const [400, 1200, 3000]) {
      Future<void>.delayed(Duration(milliseconds: ms), () {
        if (_subscription == null) return; // stopped meanwhile
        ref.read(deviceLinkProvider.notifier).refresh();
        ref.read(deviceLabelProvider.notifier).refresh();
      });
    }
  }

  void stop() {
    _subscription?.cancel();
    _subscription = null;
    // Drain pending sync-timeout timers so none fires into a now-idle notifier.
    for (final t in _syncTimeouts.values) {
      t.cancel();
    }
    _syncTimeouts.clear();
    state = false;
  }

  /// The 18+ server this computer just consented to join: once the join lands, it
  /// offers the phones' setting once.
  String? _offerPhonesAfterJoin;

  /// A server this phone hides as age-restricted: nothing about it may notify,
  /// toast or count.
  bool _ageHidden(String serverId) =>
      serverId.isNotEmpty && ref.read(ageGateProvider.notifier).hides(serverId);

  /// The gate or the hidden set moved: reload what depends on it, and leave a
  /// server that is hidden now.
  Future<void> _onAgeGateChanged() async {
    // Our computers' choice arrived: nothing is left to wait for.
    ref.read(ageGateProvider.notifier).release();
    await ref.read(ageGateProvider.notifier).load();
    await ref.read(serverListProvider.notifier).loadFromDb();
    final hidden = ref.read(ageGateProvider).hidden;
    ref.read(unreadProvider.notifier).dropServers(hidden);
    ref.read(mentionPreviewProvider.notifier).dropServers(hidden);
    final selected = ref.read(selectedServerProvider);
    final openHere = selected != null && hidden.contains(selected);
    if (openHere) {
      ref.read(selectedServerProvider.notifier).state = null;
      ref.read(selectedChannelProvider.notifier).state = null;
      ref.read(serverSettingsOpenProvider.notifier).state = false;
    }
    // A room's audio and video would keep playing behind the minimised bar. A
    // meeting is no listed server, so the gate never hides one.
    final room = ref.read(voiceChannelProvider).currentServerId;
    final inRoom =
        room != null && !room.startsWith('conf:') && hidden.contains(room);
    if (inRoom) {
      await ref.read(voiceChannelProvider.notifier).leaveChannel();
    }
    if (openHere || inRoom) {
      showEventToast(
          'This server was marked NSFW and is hidden on this device.',
          kind: 'age_hidden');
    }
  }

  void _refreshServerState(String serverId) {
    ref.read(serverListProvider.notifier).onServerUpdated(serverId);
    ref.invalidate(serverMembersProvider(serverId));
    ref.invalidate(serverLabelsProvider(serverId));
    ref.invalidate(serverEmotesProvider(serverId));
    ref.invalidate(serverStickersProvider(serverId));
    ref.invalidate(serverIsNsfwProvider(serverId));
    ref.invalidate(serverAfkVoiceProvider(serverId));
    ref.invalidate(myPermissionsProvider(serverId));
    ref.invalidate(myRoleProvider(serverId));
    ref.invalidate(myMuteStatusProvider(serverId));
    ref.invalidate(serverRecoveryProvider(serverId));
    ref.invalidate(refoldReviewsProvider(serverId));
    ref.invalidate(inviteLinkProvider(serverId));
    ref.invalidate(restoreChoicesProvider);
    // Server events reach us once the CRDT actor has committed (the Rust event
    // forwarder waits up to 2 s), so a read here is current; the ramp covers a
    // commit slower than that wait. channelListProvider drives the desktop shell
    // and open mobile chat route, serverChannelsProvider the mobile Chats tab.
    _reloadChannelsWithRetry(serverId);
    _evictVoiceIfInvisible(serverId);
    _rekeyVoiceRoom(serverId);
  }

  /// A room of [serverId] we sit in may have become restricted, or open.
  void _rekeyVoiceRoom(String serverId) => ref
      .read(voiceChannelProvider.notifier)
      .onServerAccessChanged(serverId)
      .catchError((_) {});

  /// If we're in a VOICE channel on [serverId] that we can no longer SEE, hang
  /// up: the UI equivalent of pressing Disconnect. Belt-and-suspenders next to
  /// the Rust auto-leave, so the call genuinely ends whether or not that event
  /// lands. Re-checks on a ramp because role state lands via the CrdtStore.
  /// A room marked NSFW while we sit in it is still ours to be in, unless this
  /// phone may not show one ([hiddenChannelsEffectsProvider] leaves it first).
  void _evictVoiceIfInvisible(String serverId) {
    const delays = [Duration(milliseconds: 150), Duration(milliseconds: 600),
        Duration(milliseconds: 1400)];
    for (final d in delays) {
      Future.delayed(d, () async {
        final vc = ref.read(voiceChannelProvider);
        if (!vc.isInVoiceChannel) return;
        if (vc.currentServerId != serverId) return;
        final cid = vc.currentChannelId;
        if (cid == null) return;

        // Channel gone (deleted / kicked) or the Rust-computed predicate now
        // excludes us. Read by server id: with another server on screen
        // nothing keeps this one's channels loaded.
        final ChannelInfo? ch;
        try {
          ch = (await ChannelListNotifier.fetchChannels(serverId))[cid];
        } catch (_) {
          return; // a later tick re-checks
        }
        final now = ref.read(voiceChannelProvider);
        if (now.currentServerId != serverId || now.currentChannelId != cid) {
          return;
        }
        final canStay = ch != null &&
            ref.read(ageGateProvider).showsChannel(ch, ownRoom: cid);
        if (!canStay) {
          debugPrint('[HOLLOW-VC] Lost visibility to active voice channel $cid — hanging up');
          ref.read(voiceChannelProvider.notifier).leaveChannel();
        }
      });
    }
  }

  /// Re-read channels for a server on a short ramp to defeat the CrdtStore
  /// fire-and-forget write race. The per-server snapshot refreshes every tick;
  /// the selected-server map only while that server is still selected.
  void _reloadChannelsWithRetry(String serverId) {
    const delays = [Duration.zero, Duration(milliseconds: 120),
        Duration(milliseconds: 400), Duration(milliseconds: 1000)];
    for (final d in delays) {
      Future.delayed(d, () {
        ref.invalidate(serverChannelsProvider(serverId));
        // Mute state rides the same fire-and-forget write, so it needs the same
        // ramp: a single immediate invalidate reads stale DB.
        ref.invalidate(mutedMembersProvider(serverId));
        ref.invalidate(myMuteStatusProvider(serverId));
        if (ref.read(selectedServerProvider) == serverId) {
          ref.read(channelListProvider.notifier).loadForServer(serverId);
          ref.read(channelLayoutProvider.notifier).loadForServer(serverId);
        }
      });
    }
  }

  /// Servers [_rereadChannels] is reading, and whether another sync landed since.
  final Map<String, bool> _channelRereads = {};

  /// Refreshes [serverChannelsProvider] after a sync. A catch-up can report many
  /// a second, so those that land during a read share the one that follows it.
  Future<void> _rereadChannels(String serverId) async {
    final channels = serverChannelsProvider(serverId);
    if (_channelRereads.containsKey(serverId)) {
      _channelRereads[serverId] = true;
      return;
    }
    try {
      // With nobody showing the channels, the next to open them reads anew.
      do {
        if (!ref.exists(channels)) return;
        _channelRereads[serverId] = false;
        ref.invalidate(channels);
        try {
          await ref.read(channels.future);
        } catch (_) {
          // What shows the list shows the failure.
        }
      } while (_channelRereads[serverId] ?? false);
    } finally {
      _channelRereads.remove(serverId);
    }
  }

  /// Feeds [event] through the same handling a node event gets.
  @visibleForTesting
  void debugDispatch(NetworkEvent event) => _dispatch(event);

  void _dispatch(NetworkEvent event) {
    // SECURITY: an unhandled exception here would kill the event loop.
    try {
    switch (event) {
      case NetworkEvent_PeerDiscovered(:final peer):
        debugPrint(
            '[HOLLOW] Peer discovered: ${peer.peerId} at ${peer.addresses}');
        ref.read(peersProvider.notifier).addPeer(peer.peerId, peer.addresses);
        ref.read(connectionStatusProvider.notifier).onPeerConnected(peer.peerId);
        // A peer we are in a call with is back in the relay's rooms, so the shortened
        // hold-open window no longer applies. See CallNotifier.handlePeerDisconnected.
        ref.read(callProvider.notifier).handlePeerReconnected(peer.peerId);

      case NetworkEvent_TurnCredentials(
          :final username, :final password, :final uris):
        ref.read(iceConfigProvider.notifier).setTurnCredentials(
            username: username, password: password, uris: uris);

      case NetworkEvent_MediaForwarderInfo(:final peerId, :final online):
        ref
            .read(forwarderInfoProvider.notifier)
            .setInfo(peerId: peerId, online: online)
            .catchError((_) {});

      case NetworkEvent_PeerExpired(:final peerId):
        ref.read(peersProvider.notifier).removePeer(peerId);
        ref.read(invisiblePeersProvider.notifier).removePeer(peerId);
        ref.read(webRtcProvider.notifier).disconnectPeer(peerId);
        // Don't deselect — friends stay visible when offline.

      case NetworkEvent_PeerDisconnected(:final peerId):
        debugPrint('[HOLLOW] Peer disconnected: $peerId');
        ref.read(peersProvider.notifier).removePeer(peerId);
        ref.read(invisiblePeersProvider.notifier).removePeer(peerId);
        ref.read(connectionStatusProvider.notifier).onPeerDisconnected(peerId);
        ref.read(webRtcProvider.notifier).disconnectPeer(peerId);
        ref.read(callProvider.notifier).handlePeerDisconnected(peerId);
        ref.read(voiceChannelProvider.notifier).onPeerDisconnected(peerId);
        // Don't deselect — friends stay visible when offline.

      case NetworkEvent_RoomCleared():
        // Fired on an active-room SWITCH, NOT on connection loss. Do NOT clearAll()
        // peers or null the selection: that blanked the chat pane during transient
        // instability and flipped every conversation to "offline". Peers repopulate
        // via PeerJoined / Members, and the relay's state is the source of truth.
        debugPrint('[HOLLOW] Room cleared (non-destructive — peers/selection preserved)');

      case NetworkEvent_Listening(:final address):
        debugPrint('[HOLLOW] Listening: $address');

      case NetworkEvent_MessageReceived(:final fromPeer, :final text, :final timestamp, :final messageId, :final replyToMid, :final linkPreview, :final signature, :final publicKey, :final isOwn, :final duplicate, :final albumId):
        // MULTI-DEVICE: unread counts, the seen pointer, mute and notifications key
        // on the MASTER identity. Belt-and-braces (the main receive path already
        // resolves), protecting the pill from a device-keyed entry markDmSeen misses.
        final dmMaster = ref.read(deviceLinkProvider).identityOf(fromPeer);
        final arrival = ref.read(chatProvider.notifier).receiveMessage(
              fromPeer, text, timestamp, messageId, replyToMid,
              linkPreview: linkPreview,
              signature: signature,
              publicKey: publicKey,
              albumId: albumId,
              isOwn: isOwn,
            );
        // Not shown: a late one that only scrolling up finds, so nobody saw it.
        final shown = arrival != Arrival.outOfSight;
        // A sibling echo of OUR OWN sent message: outgoing, so it must NOT mark the
        // conversation unread, notify, or read as the friend typing.
        if (isOwn) {
          // We just participated from another device, so clear typing and mark read.
          ref.read(typingProvider.notifier).clearTyping(dmMaster, dmMaster);
          // A late one says nothing of what lies below it.
          if (arrival == Arrival.atEnd) {
            ref.read(unreadProvider.notifier).markDmSeen(
                dmMaster, messageId.isNotEmpty ? messageId : null,
                late: false);
          }
          break;
        }
        ref.read(typingProvider.notifier).clearTyping(fromPeer, fromPeer);
        // A duplicate delivery (a sync batch or fetch-node insert beat the live
        // message): the append stays idempotent, but unread and notifications must
        // NOT re-fire or a replay double-counts the pill and re-toasts.
        if (duplicate) break;
        // Track unread DM, only if not muted. "Viewing" needs the window VISIBLE and
        // ACTIVE: alt-tabbed away or backgrounded is not reading, and without the
        // active check a backgrounded open chat suppressed its OS notification.
        final windowVisible = ref.read(windowVisibleProvider);
        final appActive = _appActive;
        final isViewingDm = shown &&
            _isViewingDm(dmMaster, inSight: arrival == Arrival.inSight);
        // Landed in front of the person (scrolled up or not): never "new".
        if (shown && windowVisible && appActive) {
          ref
              .read(unreadMarkerProvider.notifier)
              .noteLive(dmMarkerKey(dmMaster), messageId);
        }
        final isDmMuted = !ref
            .read(notificationSettingsProvider.notifier)
            .isDmEnabled(dmMaster);
        // On screen further up it was seen as it came, but not what lies below it.
        final seenAbove = isViewingDm && arrival == Arrival.inSight;
        if (!isDmMuted && !seenAbove) {
          ref.read(unreadProvider.notifier).onDmMessage(
              dmMaster, messageId, isViewingDm,
              above: !shown,
              at: DateTime.fromMillisecondsSinceEpoch(timestamp));
        }
        if (!isViewingDm && !isDmMuted) {
          _albumNotifications.offer(
            albumId: albumId,
            conversation: 'dm:$dmMaster',
            text: text,
            textFor: (caption, count) => _albumText(caption, count, [
              for (final m in ref.read(chatProvider)[fromPeer] ?? const [])
                if (m.albumId == albumId) m.fileAttachment,
            ]),
            fire: (body) => _notifyDm(dmMaster, body, replyToMid, messageId,
                shown: shown),
          );
        } else if (isViewingDm && !Platform.isAndroid && !Platform.isIOS) {
          // The one path that produces NO notification and NO log downstream. If this
          // shows while the window was behind another app, `windowFocusedProvider` is
          // stuck on true (a missed onWindowBlur) and THAT is the bug.
          notifLog('DM suppressed by the viewing gate — '
              'visible=$windowVisible focused=$appActive');
        }

      case NetworkEvent_ChannelMessageReceived(
            :final serverId, :final channelId, :final fromPeer, :final text, :final timestamp, :final messageId, :final replyToMid, :final linkPreview, :final signature, :final publicKey, :final mentionsMe, :final duplicate, :final isOwn, :final albumId):
        // See the DM arm above.
        final chats = ref.read(channelChatProvider.notifier);
        final shown = chats.receiveMessage(
              serverId, channelId, fromPeer, text, timestamp, messageId, replyToMid,
              linkPreview: linkPreview,
              signature: signature,
              publicKey: publicKey,
              albumId: albumId,
            );
        // A late one takes its place above later ones, and those are what a reader at
        // the bottom read last.
        final newestId =
            (shown ? chats.latestIdOf(serverId, channelId) : null) ?? messageId;
        final isNewest = shown && newestId == messageId;
        ref.read(typingProvider.notifier).clearTyping('$serverId:$channelId', fromPeer);
        if (_ageHidden(serverId)) break;
        // Our own post from another device (#80): being last to speak reads the
        // channel, so it must never count unread, notify, or feed the hint path.
        if (isOwn) {
          if (messageId.isNotEmpty) _processedChannelMessageIds.add(messageId);
          if (isNewest) {
            ref.read(unreadProvider.notifier).markChannelSeen(
                serverId, channelId, messageId.isNotEmpty ? messageId : null);
          }
          break;
        }
        // Duplicate delivery (row already in DB via a sync batch): the append keeps
        // an open pane current, but unread and notifications must not re-fire.
        if (duplicate) break;
        // Blocked sender: Rust drops DM surfaces at ingest, but channel messages
        // still flow, so they must not produce badges or notifications. Compare the
        // sender's MASTER identity (the block list is master-keyed).
        final senderMasterBlocked = ref
            .read(blockedUsersProvider)
            .contains(ref.read(deviceLinkProvider).identityOf(fromPeer));
        // Track unread channel message only if not muted, visible, viewing, scrolled
        // to bottom and app-active. See the DM gate above.
        final chAppActive = (Platform.isAndroid || Platform.isIOS)
            ? !ref.read(appLifecycleProvider).isBackground
            : ref.read(windowFocusedProvider);
        final isViewingChannel = shown &&
            ref.read(windowVisibleProvider) &&
            chAppActive &&
            ref.read(selectedServerProvider) == serverId &&
            ref.read(selectedChannelProvider) == channelId &&
            ref.read(chatAtBottomProvider);
        // Landed in front of the person (scrolled up or not): never "new".
        if (shown && ref.read(windowVisibleProvider) && chAppActive) {
          ref
              .read(unreadMarkerProvider.notifier)
              .noteLive(channelMarkerKey(serverId, channelId), messageId);
        }
        // Its hint got here first and already counted it: never count it twice.
        // Live, the hint routinely wins the race (it skips the store), so the
        // post still notifies; one repaired long after (a ring overflow, then
        // the gap repair) does not.
        final hintAt =
            messageId.isEmpty ? null : _hintCountedAt.remove(messageId);
        final hintCounted = messageId.isNotEmpty &&
            _processedChannelMessageIds.contains(messageId);
        if (hintCounted &&
            (hintAt == null ||
                DateTime.now().difference(hintAt) > hintLiveWindow)) {
          break;
        }
        final notifSettings = ref.read(notificationSettingsProvider.notifier);
        final channelNotifLevel =
            notifSettings.effectiveChannelLevel(serverId, channelId);
        final unreadLevel =
            notifSettings.effectiveUnreadLevel(serverId, channelId);
        final isChannelMuted =
            channelNotifLevel == NotificationLevel.nothing;
        // Rust judges it, by the rule push uses (names, @everyone, a reply to us).
        // Never re-read the text or `replyToMid` here: a second rule disagrees with
        // push, and "is a reply" alone made every reply a mention (#42).
        final isMentionFiltered = channelNotifLevel == NotificationLevel.mentions && !mentionsMe;
        // A server never set notifies on mentions only but counts every post.
        final unreadFiltered = unreadLevel == NotificationLevel.nothing ||
            (unreadLevel == NotificationLevel.mentions && !mentionsMe);
        if (!unreadFiltered && !senderMasterBlocked) {
          if (!hintCounted) {
            ref.read(unreadProvider.notifier).onChannelMessage(
                serverId,
                channelId,
                isViewingChannel ? newestId : messageId,
                isViewingChannel,
                isMention: mentionsMe,
                above: !isNewest);
          }
          // The hint carries no text, so a live post records the preview even
          // when its hint already counted it.
          if (mentionsMe && !isViewingChannel) {
            ref.read(mentionPreviewProvider.notifier).record(MentionPreview(
                  serverId: serverId,
                  channelId: channelId,
                  senderId: ref.read(deviceLinkProvider).identityOf(fromPeer),
                  text: text,
                  at: DateTime.fromMillisecondsSinceEpoch(timestamp.toInt()),
                ));
          }
        }
        // Track message ID for hint dedup (even if mention-filtered).
        _processedChannelMessageIds.add(messageId);
        if (_processedChannelMessageIds.length > 500) {
          final toRemove = _processedChannelMessageIds.take(250).toList();
          _processedChannelMessageIds.removeAll(toRemove);
        }
        if (!isViewingChannel &&
            !isChannelMuted &&
            !isMentionFiltered &&
            !senderMasterBlocked) {
          _albumNotifications.offer(
            albumId: albumId,
            conversation: '$serverId:$channelId:'
                '${ref.read(deviceLinkProvider).identityOf(fromPeer)}',
            text: text,
            textFor: (caption, count) => _albumText(caption, count, [
              for (final m in ref.read(channelChatProvider)['$serverId:$channelId'] ??
                  const [])
                if (m.albumId == albumId) m.fileAttachment,
            ]),
            fire: (body) => _notifyChannelWithName(
                serverId, channelId, fromPeer, body, mentionsMe, messageId),
          );
        } else if (isViewingChannel &&
            !Platform.isAndroid &&
            !Platform.isIOS) {
          // See the DM gate above — this is the silent branch.
          notifLog('channel suppressed by the viewing gate — '
              'focused=$chAppActive');
        }

      case NetworkEvent_SessionEstablished(:final peerId):
        ref.read(peersProvider.notifier).markEncrypted(peerId);
        ref.read(connectionStatusProvider.notifier).onSessionEstablished(peerId);
        // After re-key, clear "Sync failed" for servers where this peer is a member.
        _clearFailedSyncForPeer(peerId);
        ref.read(webRtcProvider.notifier).ensureConnection(peerId);

      case NetworkEvent_MessageSent(
            :final toPeer, :final messageId, :final timestamp, :final signature, :final publicKey):
        // Hydrate the optimistic entry with Rust's signed timestamp + sig/pk so the
        // Message Proof dialog shows VERIFIED on fresh sends: Dart's DateTime.now()
        // can differ from Rust's by a few ms, breaking canonical payload parity.
        ref.read(chatProvider.notifier).hydrateSignature(
              toPeer, messageId, timestamp.toInt(), signature, publicKey,
            );

      case NetworkEvent_ChannelMessageSent(
            :final serverId, :final channelId, :final messageId, :final timestamp, :final signature, :final publicKey):
        ref.read(channelChatProvider.notifier).hydrateSignature(
              serverId, channelId, messageId, timestamp.toInt(), signature, publicKey,
            );

      case NetworkEvent_MessageSendFailed(:final toPeer, :final error):
        ref.read(chatProvider.notifier).addSendFailure(toPeer, error);

      case NetworkEvent_Error(:final message):
        debugPrint('[HOLLOW] $message');
        ref.read(nodeProvider.notifier).state =
            ref.read(nodeProvider).copyWith(error: message);

      case NetworkEvent_ServerCreated(:final serverId, :final name):
        debugPrint('[HOLLOW] Server created: $name ($serverId)');
        ref.read(serverListProvider.notifier).onServerCreated(serverId, name);
        ref.read(serverStripLayoutProvider.notifier).onServerCreated(serverId);

      case NetworkEvent_ServerUpdated(:final serverId):
        debugPrint('[HOLLOW] Server updated: $serverId');
        ref.read(channelPeekProvider.notifier).recheckAccess(serverId).catchError((_) {});
        // A server flagged while open, or while we sit in its room, leaves at once;
        // any other move in the hidden set reaches us as AgeGateChanged.
        if (ref.read(ageGateModeProvider) != AgeGateMode.desktop &&
            (ref.read(selectedServerProvider) == serverId ||
                ref.read(voiceChannelProvider).currentServerId == serverId)) {
          _onAgeGateChanged().catchError((_) {});
        }
        ref.read(serverAvatarProvider.notifier).loadAvatar(serverId);
        ref.read(serverAvatarAnimProvider.notifier).loadAnim(serverId);
        ref.read(serverBannerProvider.notifier).loadBanner(serverId);
        _refreshServerState(serverId);

      case NetworkEvent_EmoteAssetsReceived(:final hashes):
        debugPrint('[HOLLOW] Emote assets received: ${hashes.length}');
        clearRequestedEmotes(hashes);
        for (final hash in hashes) {
          ref.invalidate(emoteBytesProvider(hash));
        }
        ref.read(serverBannerProvider.notifier).onAssetsReceived(hashes);
        ref.read(serverAvatarAnimProvider.notifier).onAssetsReceived(hashes);
        ref.read(avatarFrameProvider.notifier).onAssetsReceived(hashes);
        ref.read(profileAnimProvider.notifier).onAssetsReceived(hashes);
        ref.read(openBackgroundsProvider).onAssetsReceived(hashes);
        // GIF-sized blobs grow the asset cache fast, so the cap applies here too.
        _enforceStorageCaps();

      case NetworkEvent_PersonalEmotesUpdated():
        ref.invalidate(personalEmotesProvider);

      case NetworkEvent_JoinsWaiting(:final serverId):
        ref.read(ownerNoticeProvider.notifier).show(serverId, OwnerNotice.joinsWaiting);

      case NetworkEvent_CheckpointTooLarge(:final serverId):
        ref.read(ownerNoticeProvider.notifier).show(serverId, OwnerNotice.checkpointTooLarge);

      case NetworkEvent_ChannelAdded(
            :final serverId, :final channelId, :final name, :final channelType):
        debugPrint('[HOLLOW] Channel added: $name ($channelId) type=$channelType in $serverId');
        ref
            .read(channelListProvider.notifier)
            .onChannelAdded(serverId, channelId, name, channelType: channelType);
        // channelListProvider above is the selected server's only; a phone page and
        // other servers' lists read this one. Rust sends the event once it is saved.
        ref.invalidate(serverChannelsProvider(serverId));
        ref.read(serverListProvider.notifier).onServerUpdated(serverId);

      case NetworkEvent_ChannelOlderPage():
        // Peeked rows go to the peek cache only: never unread counts, mentions,
        // notifications, previews, search, read marks or typing.
        ref.read(channelPeekProvider.notifier).onPage(event);

      case NetworkEvent_ChannelPinnedPage():
        // Pinned posts past the window: the peek cache only, like every peeked row.
        ref.read(channelPeekProvider.notifier).onPinnedPage(event);

      case NetworkEvent_ChannelPeekedChanged(
            :final serverId, :final channelId, :final messageId, :final deletedAt, :final newText, :final editedAt):
        // A peek-verified change reaches the peek caches only, never a saved row that
        // shares the id.
        ref.read(channelPeekProvider.notifier).applyChange(serverId, channelId, messageId,
            deletedAt: deletedAt?.toInt(), newText: newText, editedAt: editedAt?.toInt());

      case NetworkEvent_ChannelRemoved(:final serverId, :final channelId):
        debugPrint('[HOLLOW] Channel removed: $channelId in $serverId');
        ref.read(channelPeekProvider.notifier).drop(serverId, channelId);
        ref
            .read(channelListProvider.notifier)
            .onChannelRemoved(serverId, channelId);
        ref.invalidate(serverChannelsProvider(serverId));
        ref.read(serverListProvider.notifier).onServerUpdated(serverId);

      case NetworkEvent_ChannelRenamed(
            :final serverId, :final channelId, :final newName):
        debugPrint(
            '[HOLLOW] Channel renamed: $channelId to $newName in $serverId');
        ref
            .read(channelListProvider.notifier)
            .onChannelRenamed(serverId, channelId, newName);
        ref.invalidate(serverChannelsProvider(serverId));
        ref.read(serverListProvider.notifier).onServerUpdated(serverId);

      case NetworkEvent_ServerDeleted(:final serverId):
        debugPrint('[HOLLOW] Server deleted: $serverId');
        ref.read(channelPeekProvider.notifier).dropServer(serverId);
        ref.read(serverListProvider.notifier).onServerDeleted(serverId);
        ref.read(serverStripLayoutProvider.notifier).onServerDeleted(serverId);
        if (ref.read(selectedServerProvider) == serverId) {
          ref.read(selectedServerProvider.notifier).state = null;
          ref.read(selectedChannelProvider.notifier).state = null;
          ref.read(serverSettingsOpenProvider.notifier).state = false;
        }

      case NetworkEvent_MemberJoined(:final serverId, :final peerId):
        debugPrint('[HOLLOW] Member joined: $peerId in $serverId');
        ref.read(serverListProvider.notifier).onServerUpdated(serverId);
        ref.invalidate(serverMembersProvider(serverId));

      case NetworkEvent_MemberLeft(:final serverId, :final peerId):
        debugPrint('[HOLLOW] Member left: $peerId in $serverId');
        final localId = ref.read(identityProvider).peerId;
        if (peerId == localId) {
          ref.read(serverListProvider.notifier).onServerDeleted(serverId);
          ref.read(serverStripLayoutProvider.notifier).onServerDeleted(serverId);
          if (ref.read(selectedServerProvider) == serverId) {
            ref.read(selectedServerProvider.notifier).state = null;
            ref.read(selectedChannelProvider.notifier).state = null;
            ref.read(serverSettingsOpenProvider.notifier).state = false;
          }
        } else {
          ref.read(serverListProvider.notifier).onServerUpdated(serverId);
          ref.invalidate(serverMembersProvider(serverId));
        }

      case NetworkEvent_SyncCompleted(:final serverId, :final opsApplied):
        debugPrint('[HOLLOW] Sync completed: $serverId ($opsApplied ops)');
        _rekeyVoiceRoom(serverId);
        ref.invalidate(serverAfkVoiceProvider(serverId));
        ref.read(serverListProvider.notifier).onServerUpdated(serverId);
        ref.read(serverAvatarProvider.notifier).loadAvatar(serverId);
        ref.read(serverAvatarAnimProvider.notifier).loadAnim(serverId);
        ref.read(serverBannerProvider.notifier).loadBanner(serverId);
        ref.invalidate(serverMembersProvider(serverId));
        _rereadChannels(serverId).catchError((_) {});
        if (ref.read(selectedServerProvider) == serverId) {
          ref.read(channelListProvider.notifier).loadForServer(serverId);
          ref.read(channelLayoutProvider.notifier).loadForServer(serverId);
        }
        if (_ageHidden(serverId)) break;
        // Recompute server unread counts for ALL servers (including selected) to
        // pick up messages that arrived while offline.
        crdt_api
            .getServerChannels(serverId: serverId)
            .then((channels) => _recountUnread(serverId, channels))
            .catchError((_) {});

      case NetworkEvent_ServerJoined(
            :final serverId, :final name, :final quiet, :final fromSibling):
        debugPrint('[HOLLOW] Server joined: $name ($serverId)'
            '${quiet ? ' quietly' : fromSibling ? ' by our other device' : ''}');
        ref.read(ageGateProvider.notifier).loadChannels(serverId, true);
        applyServerJoined(ref.read,
            serverId: serverId, name: name, quiet: quiet, fromSibling: fromSibling);
        if (_offerPhonesAfterJoin == serverId && !quiet && !fromSibling) {
          _offerPhonesAfterJoin = null;
          offerAgeGateForPhones(ref).catchError((_) {});
        }

      // Rust no longer emits this on the 15 second timeout (that path PARKS the
      // join). The arm stays for other emitters and older nodes.
      case NetworkEvent_ServerJoinFailed(:final serverId, :final reason):
        debugPrint('[HOLLOW] Server join failed: $serverId — $reason');
        ref.read(pendingJoinsProvider.notifier).endJoining(serverId);
        showEventToast('Failed to join server: $reason',
            kind: 'join_failed', type: HollowToastType.error);

      // Nobody was online to answer: the request is parked, not failed.
      case NetworkEvent_ServerJoinParked(:final serverId):
        onServerJoinParked(ref, serverId);

      case NetworkEvent_PendingJoinUpdated(
            :final serverId, :final state, :final reason):
        onPendingJoinUpdated(ref, serverId, state, reason);

      case NetworkEvent_MessageSyncStarted(:final serverId, :final peerId):
        debugPrint('[HOLLOW] Message sync started for $serverId with $peerId');
        ref.read(syncingPeersProvider.notifier).addPeer(serverId, peerId);
        final current = ref.read(serverSyncStatusProvider(serverId));
        ref.read(syncStatusProvider.notifier).setStatus(
          serverId,
          current == ServerSyncStatus.failed
              ? ServerSyncStatus.retrying
              : ServerSyncStatus.syncing,
        );
        _syncTimeouts[serverId]?.cancel();
        _syncTimeouts[serverId] = Timer(const Duration(seconds: 10), () {
          final status = ref.read(serverSyncStatusProvider(serverId));
          if (status == ServerSyncStatus.syncing ||
              status == ServerSyncStatus.retrying) {
            ref.read(syncStatusProvider.notifier).setStatus(
                  serverId, ServerSyncStatus.idle);
            ref.read(syncingPeersProvider.notifier).clearServer(serverId);
          }
          _syncTimeouts.remove(serverId);
        });

      case NetworkEvent_MessageSyncCompleted(
            :final serverId, :final newMessageCount):
        debugPrint(
            '[HOLLOW] Message sync: $newMessageCount new messages for $serverId');
        _syncTimeouts[serverId]?.cancel();
        _syncTimeouts.remove(serverId);
        ref.read(syncingPeersProvider.notifier).clearServer(serverId);
        ref.read(syncProgressProvider.notifier).completed(serverId);
        ref.read(syncStatusProvider.notifier).setStatus(
            serverId, ServerSyncStatus.synced);
        // A page may have started or filled what a late joiner lacks.
        ref.invalidate(channelHistoryCoverageProvider);
        ref.invalidate(channelHistoryCheckProvider);
        final selectedServer = ref.read(selectedServerProvider);
        final selectedChannel = ref.read(selectedChannelProvider);
        if (newMessageCount > 0) {
          // New messages arrived: clear the cache so the next view loads fresh from DB.
          // A channel some pane shows is merged instead, so a person reading far back
          // keeps their place while a history fill lands page after page.
          final chats = ref.read(channelChatProvider.notifier);
          chats.clearServerCache(serverId, keepOpen: true);
          for (final channel in {
            ...chats.openChannelsOf(serverId),
            if (selectedServer == serverId && selectedChannel != null)
              selectedChannel,
          }) {
            chats.mergeFromDb(serverId, channel);
          }
        } else if (selectedServer == serverId && selectedChannel != null) {
          // No new messages, but reactions may have synced; refresh those only.
          ref
              .read(channelChatProvider.notifier)
              .reloadReactions(serverId, selectedChannel);
        }
        // Always refresh pins (lightweight, no sync loop risk).
        if (selectedServer == serverId && selectedChannel != null) {
          ref
              .read(pinnedProvider.notifier)
              .loadPins(serverId, selectedChannel);
        }

        // Files are downloaded on demand when visible (channel_chat_pane.dart).

        // Recompute unread counts from DB only when the sync actually inserted
        // something: every channel open fires a sync, and an unconditional recount
        // on a no-op completion resurrected stale counts for untouched channels.
        if (newMessageCount > 0 && !_ageHidden(serverId)) {
          debugPrint('[HOLLOW] Triggering recomputeServerUnread for $serverId (newMsgCount=$newMessageCount)');
          crdt_api.getServerChannels(serverId: serverId).then((channels) {
            debugPrint('[HOLLOW] recomputeServerUnread: ${channels.length} channels for $serverId');
            _recountUnread(serverId, channels);
          }).catchError((e) {
            debugPrint('[HOLLOW] recomputeServerUnread failed: $e');
          });
        }

      case NetworkEvent_MessageSyncFailed(:final serverId, :final error):
        debugPrint('[HOLLOW] Message sync failed for $serverId: $error');
        _syncTimeouts[serverId]?.cancel();
        _syncTimeouts.remove(serverId);
        ref.read(syncingPeersProvider.notifier).clearServer(serverId);
        ref.read(syncProgressProvider.notifier).clearServer(serverId);
        // Transient decrypt failures during re-key show "Retrying", not "Failed".
        final isReKeying = error.contains('re-keying') ||
            error.contains('re-key');
        ref.read(syncStatusProvider.notifier).setStatus(
            serverId,
            isReKeying
                ? ServerSyncStatus.retrying
                : ServerSyncStatus.failed);

      case NetworkEvent_MessageSyncProgress(
            :final serverId,
            :final channelId,
            :final receivedCount,
            :final totalCount,
            :final older,
            :final reached,
            :final done):
        debugPrint(
            '[HOLLOW] Sync progress: $receivedCount/$totalCount for $channelId in $serverId');
        // Reset sync timeout — progress is happening.
        _syncTimeouts[serverId]?.cancel();
        _syncTimeouts[serverId] = Timer(const Duration(seconds: 10), () {
          final status = ref.read(serverSyncStatusProvider(serverId));
          if (status == ServerSyncStatus.syncing ||
              status == ServerSyncStatus.retrying) {
            ref.read(syncStatusProvider.notifier).setStatus(
                  serverId, ServerSyncStatus.idle);
            ref.read(syncingPeersProvider.notifier).clearServer(serverId);
          }
          _syncTimeouts.remove(serverId);
        });
        ref.read(syncProgressProvider.notifier).updateProgress(
            serverId, receivedCount, totalCount,
            olderChannel: older ? channelId : null,
            reached: reached,
            done: done);

      case NetworkEvent_RoleChanged(:final serverId, :final peerId, :final newRole):
        debugPrint('[HOLLOW] Role changed: $peerId is now $newRole in $serverId');
        _refreshServerState(serverId);

      case NetworkEvent_DmHistoryProgress(
            :final peerId,
            :final loaded,
            :final reached,
            :final done):
        ref
            .read(dmOlderProgressProvider.notifier)
            .update(peerId, loaded, reached, done: done);

      case NetworkEvent_DmSyncCompleted(:final peerId, :final newMessageCount):
        debugPrint('[HOLLOW] DM sync completed for $peerId: $newMessageCount new messages');
        final chatNotifier = ref.read(chatProvider.notifier);
        if (newMessageCount > 0) {
          // New messages arrived via sync: reload from DB. loadHistory replaces state
          // atomically, so live-delivered messages are never briefly wiped.
          chatNotifier.loadHistory(peerId).catchError((e) {
            debugPrint('[HOLLOW] Failed to load DM history after sync for $peerId: $e');
            return false;
          });
          ref.read(unreadProvider.notifier).recomputeDmUnread(peerId);
          _requestMissingFilesForDm(peerId);
        }
        // newMessageCount == 0: do nothing. Live-delivered messages are already in
        // memory, and clearing the cache would destroy them.

      case NetworkEvent_ProfileUpdated(:final peerId):
        debugPrint('[HOLLOW] Profile updated: $peerId');
        ref.read(profileProvider.notifier).reloadProfile(peerId);
        ref.read(avatarProvider.notifier).invalidate(peerId);
        ref.read(systemNotificationProvider.notifier).forgetAvatar(peerId);
        ref.invalidate(bannerProvider(peerId));
        ref.invalidate(showcaseAssetsProvider(peerId));
        // A re-announce is our one signal that this peer is reachable again, which
        // is when a frame asked for while they were offline can finally be pulled.
        ref.read(avatarFrameProvider.notifier).onProfileUpdated(peerId);
        ref.read(profileAnimProvider.notifier).onProfileUpdated(peerId);
        _refreshPushHints();

      case NetworkEvent_ReadMarkersReceived(:final markers):
        _applyRemoteReadMarkers(markers);

      case NetworkEvent_DeviceListUpdated(:final masterPeerId):
        // Refresh the Dart device->identity map so attribution picks the list up.
        debugPrint('[HOLLOW] Device list updated: $masterPeerId');
        ref.read(deviceLinkProvider.notifier).refresh();
        ref.read(deviceLabelProvider.notifier).refresh();
        ref.invalidate(rosterStatusProvider);
        // Our own roster moved: this device may have started or stopped waiting.
        if (masterPeerId == ref.read(identityProvider).peerId) {
          ref.read(rosterGateProvider.notifier).refresh();
        }
        // The ingest may have RE-KEYED a friend row from a device id to this master
        // (a friend added by temporary nickname was stranded under the device id).
        ref.read(friendsProvider.notifier).loadAll();
        // A device that left the roster takes its "added a device" warning with it.
        ref.read(securityAlertsProvider.notifier).refresh();

      case NetworkEvent_SecurityAlert(:final peerId, :final kind):
        // A contact's identity changed in a way worth showing. Rust already persisted
        // and deduped it; the banner in their conversation is the durable surface,
        // deliberately NOT a toast (missable, and does not survive scrollback).
        debugPrint('[HOLLOW] Security alert for $peerId: $kind');
        ref.read(securityAlertsProvider.notifier).refresh();
        // A reappearance is also what clears the destroyed banner, and Rust has
        // already dropped the stamp behind it.
        if (kind == SecurityAlertKind.identityReappeared) {
          ref.invalidate(identityDestroyedProvider(peerId));
        }

      case NetworkEvent_DeviceRemoved(:final by, :final wipeAtMs):
        // THIS device was removed: it locks, and erases itself at the deadline
        // unless the recovery phrase brings it back. Contacts already stopped
        // sending to it.
        debugPrint('[HOLLOW] This device was removed by $by');
        ref.read(rosterGateProvider.notifier).removed(by, wipeAtMs.toInt());

      case NetworkEvent_DeviceRestored():
        ref.read(rosterGateProvider.notifier).restored();
        ref.invalidate(rosterStatusProvider);

      case NetworkEvent_PendingDeviceAsking(:final devicePeerId):
        // A device restored from a backup asks to join: the shell asks the
        // person whether it is theirs.
        ref.read(pendingDeviceAsksProvider.notifier).add(devicePeerId);
        ref.invalidate(rosterStatusProvider);

      case NetworkEvent_DestroyReceived(:final scope):
        // A destroy signed by our own master reached this device, online or on
        // the first connection after it was issued.
        debugPrint('[HOLLOW] Destroy received (scope $scope) — self-nuking');
        _selfNuke('Your identity was destroyed from another device. '
            'Resetting…');

      case NetworkEvent_IdentityDestroyedByFriend(:final masterPeerId):
        // A friend destroyed their identity: their conversation gets the
        // standing banner, and Rust has already dropped our verified flag.
        debugPrint('[HOLLOW] Identity destroyed by $masterPeerId');
        ref.invalidate(identityDestroyedProvider(masterPeerId));
        ref.read(verifiedPeersProvider.notifier).load();

      case NetworkEvent_ChannelMessageEdited(
            :final serverId, :final channelId, :final messageId, :final newText, :final editedAt, :final signature, :final publicKey):
        debugPrint('[HOLLOW] Channel message edited: $messageId in $serverId/$channelId');
        ref.read(channelChatProvider.notifier).applyEdit(
              serverId, channelId, messageId, newText, editedAt,
              signature: signature,
              publicKey: publicKey,
            );

      case NetworkEvent_DmMessageEdited(
            :final peerId, :final messageId, :final newText, :final editedAt, :final signature, :final publicKey):
        debugPrint('[HOLLOW] DM message edited: $messageId from $peerId');
        ref.read(chatProvider.notifier).applyEdit(
              peerId, messageId, newText, editedAt,
              signature: signature,
              publicKey: publicKey,
            );

      // A link preview landed on a message sent before its fetch finished (#45).
      // Deliberately NOT applyEdit: text is unchanged and editedAt stays null.
      case NetworkEvent_ChannelLinkPreviewUpdated(
            :final serverId, :final channelId, :final messageId, :final preview):
        debugPrint('[HOLLOW] Link preview for $messageId in $serverId/$channelId');
        ref.read(channelChatProvider.notifier).applyLinkPreview(
            serverId, channelId, messageId, preview);

      case NetworkEvent_DmLinkPreviewUpdated(
            :final peerId, :final messageId, :final preview):
        debugPrint('[HOLLOW] Link preview for DM $messageId from $peerId');
        ref.read(chatProvider.notifier).applyLinkPreview(peerId, messageId, preview);

      case NetworkEvent_ChannelMessageDeleted(
            :final serverId, :final channelId, :final messageId, :final deletedAt):
        debugPrint('[HOLLOW] Channel message deleted: $messageId in $serverId/$channelId');
        ref.read(channelChatProvider.notifier).applyDelete(
            serverId, channelId, messageId, deletedAt);

      case NetworkEvent_DmMessageDeleted(
            :final peerId, :final messageId, :final deletedAt):
        debugPrint('[HOLLOW] DM message deleted: $messageId from $peerId');
        ref.read(chatProvider.notifier).applyDelete(
            peerId, messageId, deletedAt);

      case NetworkEvent_ChannelReactionAdded(
            :final serverId, :final channelId, :final messageId, :final emoji, :final reactor):
        debugPrint('[HOLLOW] Reaction $emoji on $messageId by $reactor in $serverId/$channelId');
        ref.read(channelChatProvider.notifier).applyAddReaction(
            serverId, channelId, messageId, emoji, reactor);

      case NetworkEvent_DmReactionAdded(
            :final peerId, :final messageId, :final emoji, :final reactor):
        debugPrint('[HOLLOW] DM reaction $emoji on $messageId by $reactor for $peerId');
        ref.read(chatProvider.notifier).applyAddReaction(
            peerId, messageId, emoji, reactor);

      case NetworkEvent_ChannelReactionRemoved(
            :final serverId, :final channelId, :final messageId, :final emoji, :final reactor):
        debugPrint('[HOLLOW] Reaction $emoji removed on $messageId by $reactor in $serverId/$channelId');
        ref.read(channelChatProvider.notifier).applyRemoveReaction(
            serverId, channelId, messageId, emoji, reactor);

      case NetworkEvent_DmReactionRemoved(
            :final peerId, :final messageId, :final emoji, :final reactor):
        debugPrint('[HOLLOW] DM reaction $emoji removed on $messageId by $reactor for $peerId');
        ref.read(chatProvider.notifier).applyRemoveReaction(
            peerId, messageId, emoji, reactor);

      case NetworkEvent_FriendRequestReceived(:final peerId):
        debugPrint('[HOLLOW] Friend request received from $peerId');
        ref.read(friendsProvider.notifier).loadAll();

      case NetworkEvent_FriendRequestAccepted(:final peerId):
        debugPrint('[HOLLOW] Friend accepted by $peerId');
        ref.read(friendsProvider.notifier).loadAll();

      case NetworkEvent_FriendRequestRejected(:final peerId):
        debugPrint('[HOLLOW] Friend rejected by $peerId');
        ref.read(friendsProvider.notifier).loadAll();

      case NetworkEvent_FriendRequestsWaitingChanged():
        ref.read(friendsProvider.notifier).loadAll();

      case NetworkEvent_FriendsBackfilled(:final count):
        // Multi-device: a sibling shared our identity's friend list and the node
        // inserted rows. Reload so device-collapse online status can resolve them.
        debugPrint('[HOLLOW] Friends backfilled from sibling device: $count');
        ref.read(friendsProvider.notifier).loadAll();

      case NetworkEvent_AgeGateChanged():
        _onAgeGateChanged().catchError((_) {});

      case NetworkEvent_BlockListChanged():
        // Another device of ours blocked or unblocked someone; the node already
        // enforces it, the mirror and the push hints follow.
        ref.read(blockedUsersProvider.notifier).load().then((_) => PushHintsCache.rewriteLast()).catchError((_) {});

      case NetworkEvent_FriendRemoved(:final peerId):
        debugPrint('[HOLLOW] Friend removed: $peerId');
        ref.read(friendsProvider.notifier).loadAll();
        if (ref.read(selectedPeerProvider) == peerId) {
          ref.read(selectedPeerProvider.notifier).state = null;
        }
        final splitState = ref.read(splitViewProvider);
        if (splitState.isSplit && splitState.rightPane?.peerId == peerId) {
          ref.read(splitViewProvider.notifier).closeSplit();
        }

      case NetworkEvent_NicknameClaimed(:final nickname):
        ref.read(temporaryNicknameProvider.notifier).onClaimed(nickname);

      case NetworkEvent_NicknameReleased():
        ref.read(temporaryNicknameProvider.notifier).onReleased();

      case NetworkEvent_NicknameClaimFailed(:final error):
        ref.read(temporaryNicknameProvider.notifier).onClaimFailed(error);

      case NetworkEvent_NicknameResolved(:final nickname, :final masterId):
        handleNicknameResolved(nickname, masterId);

      case NetworkEvent_NicknameResolveFailed(:final nickname, :final error):
        debugPrint('[HOLLOW] Nickname resolve failed: $nickname — $error');
        // A send that is waiting on the lookup shows the failure at its field;
        // otherwise a bad nickname would fail in total silence.
        final overlay = hollowNavigatorKey.currentState?.overlay;
        final overlayContext = overlay?.context;
        if (!handleNicknameLookupFailed(nickname, error) &&
            overlay != null && overlayContext != null && overlayContext.mounted) {
          HollowToast.show(
            overlayContext,
            error == 'not_found'
                ? "Nickname '$nickname' not found. It may have expired."
                : friendlyError(error,
                    fallback: "Couldn't look up '$nickname'. Try again."),
            type: HollowToastType.error,
            overlayState: overlay,
          );
        }

      case NetworkEvent_LinkCodeClaimed(:final code):
        ref.read(deviceLinkSyncProvider.notifier).onCodeClaimed(code);

      case NetworkEvent_LinkCodeError(:final error, :final code):
        ref.read(deviceLinkSyncProvider.notifier).onCodeError(error, code);

      case NetworkEvent_SiblingLinkAvailable(
          :final peerId,
          :final theirMsgCount,
          :final theirFriendCount,
          :final theirHasProfile,
          :final kind,
        ):
        ref.read(deviceLinkSyncProvider.notifier).onSiblingLinkAvailable(
              peerId,
              theirMsgCount,
              theirFriendCount,
              theirHasProfile,
              kind: kind,
            );

      case NetworkEvent_LinkProgress(:final bytesReceived, :final totalBytes):
        ref.read(deviceLinkSyncProvider.notifier).onLinkProgress(
              bytesReceived.toInt(),
              totalBytes.toInt(),
            );

      case NetworkEvent_LinkComplete(
          :final msgCount,
          :final friendCount,
          :final serverCount,
        ):
        ref.read(deviceLinkSyncProvider.notifier).onLinkComplete(
              msgCount,
              friendCount,
              serverCount,
            );
        // The DB was replaced — refresh friends/profiles so the UI populates.
        ref.read(friendsProvider.notifier).loadAll();

      case NetworkEvent_LinkFailed(:final error):
        ref.read(deviceLinkSyncProvider.notifier).onLinkFailed(error);

      case NetworkEvent_LinkPushComplete():
        ref.read(deviceLinkSyncProvider.notifier).onPushComplete();

      // The relay session is gone (refused, forgotten, or there never was one).
      case NetworkEvent_RelayDisconnected():
        UnifiedPushController.instance.relayLink(false);
        ref.read(siblingCallProvider.notifier).clear();
        // A claimed nickname stays: the node claims it again on reconnect.
        ref.read(deviceLinkSyncProvider.notifier).onDisconnected();
        ref.read(connectionStatusProvider.notifier).onRelayEvent(event);

      case NetworkEvent_RelayConnected():
        UnifiedPushController.instance.relayLink(true);
        ref.read(relayLoginDenialProvider.notifier).state = null;
        ref.read(relayKeyFullProvider.notifier).state = false;
        ref.read(connectionStatusProvider.notifier).onRelayEvent(event);
        // After the status, so the link flow reads the relay as up.
        ref.read(deviceLinkSyncProvider.notifier).onRelayConnected();
        // A hangup we could not deliver while the relay was down: say it now.
        ref.read(callProvider.notifier).handleRelayReconnected();

      // The socket is gone, the session held: everything stays, sends wait.
      case NetworkEvent_RelayConnecting() || NetworkEvent_RelaySuspended():
        UnifiedPushController.instance.relayLink(false);
        ref.read(connectionStatusProvider.notifier).onRelayEvent(event);

      case NetworkEvent_ChannelNotificationHint(
            :final serverId, :final channelId, :final fromPeer,
            :final messageId,
            :final mentionsMe):
        if (_ageHidden(serverId)) break;
        final localPeerId = ref.read(identityProvider).peerId ?? '';
        // The hint carries the sender DEVICE id; one from any of our own devices
        // is our own post (#80).
        if (ref.read(deviceLinkProvider).sameIdentity(fromPeer, localPeerId)) {
          break;
        }
        // Blocked sender — no unread badges from blocked users (master-keyed).
        if (ref
            .read(blockedUsersProvider)
            .contains(ref.read(deviceLinkProvider).identityOf(fromPeer))) {
          break;
        }
        // Skip if viewing this channel (live messages handle it).
        final isViewingChannel =
            ref.read(selectedServerProvider) == serverId &&
            ref.read(selectedChannelProvider) == channelId;
        if (isViewingChannel) break;
        // Deterministic dedup against ChannelMessageReceived on a subscribed channel.
        if (messageId.isNotEmpty && _processedChannelMessageIds.contains(messageId)) break;
        // A hint only counts unread, so it follows the unread level.
        final unreadLevel = ref
            .read(notificationSettingsProvider.notifier)
            .effectiveUnreadLevel(serverId, channelId);
        if (unreadLevel == NotificationLevel.nothing) break;
        if (unreadLevel == NotificationLevel.mentions && !mentionsMe) break;
        // Use the real message ID (not a synthetic hint- ID).
        final hintMid = messageId.isNotEmpty
            ? messageId
            : 'hint-${DateTime.now().millisecondsSinceEpoch}';
        _processedChannelMessageIds.add(hintMid);
        if (messageId.isNotEmpty) {
          _hintCountedAt[messageId] = DateTime.now();
          if (_hintCountedAt.length > 500) {
            _hintCountedAt.remove(_hintCountedAt.keys.first);
          }
        }
        ref.read(unreadProvider.notifier).onChannelMessage(
            serverId, channelId, hintMid,
            false, isMention: mentionsMe);

      case NetworkEvent_TypingStarted(
            :final peerId, :final serverId, :final channelId):
        // Multi-device: the typing event carries the sender's raw DEVICE id, but DM
        // threads key on the MASTER identity, so resolve it or a multi-device
        // friend's "typing..." never shows. Channel keys are unchanged.
        final typist = ref.read(deviceLinkProvider).identityOf(peerId);
        final key = serverId.isEmpty ? typist : '$serverId:$channelId';
        ref.read(typingProvider.notifier).setTyping(key, typist);

      case NetworkEvent_PeerStatusChanged(:final peerId, :final status):
        if (status == 'invisible') {
          ref.read(invisiblePeersProvider.notifier).setInvisible(peerId);
        } else {
          ref.read(invisiblePeersProvider.notifier).setOnline(peerId);
        }

      case NetworkEvent_MessagePinned(
            :final serverId, :final channelId, :final messageId):
        debugPrint('[HOLLOW] Message pinned: $messageId in $serverId/$channelId');
        ref.read(pinnedProvider.notifier).applyPin(serverId, channelId, messageId);

      case NetworkEvent_MessageUnpinned(
            :final serverId, :final channelId, :final messageId):
        debugPrint('[HOLLOW] Message unpinned: $messageId in $serverId/$channelId');
        ref.read(pinnedProvider.notifier).applyUnpin(serverId, channelId, messageId);

      case NetworkEvent_FileHeaderReceived(
            :final fileId, :final fileName, :final sizeBytes,
            :final isImage, :final width, :final height,
            :final serverId, :final videoThumb):
        debugPrint('[HOLLOW] File header: $fileId ($fileName, $sizeBytes bytes)');
        // In erasure coding mode (6+ members), file data comes via vault shards,
        // not P2P streaming — so don't mark as "downloading".
        final isVaultMode = serverId.isNotEmpty &&
            (ref.read(serverMembersProvider(serverId)).valueOrNull?.length ?? 0) >= 6;
        ref.read(fileTransferProvider.notifier).onFileHeaderReceived(
              fileId: fileId,
              fileName: fileName,
              sizeBytes: sizeBytes.toInt(),
              isImage: isImage,
              width: width?.toInt(),
              height: height?.toInt(),
              isVaultMode: isVaultMode,
              videoThumb: videoThumb,
            );
        _reloadChatForFile(fileId);

      case NetworkEvent_FileProgress(
            :final fileId, :final chunksReceived, :final totalChunks):
        ref.read(fileTransferProvider.notifier).onFileProgress(
              fileId, chunksReceived, totalChunks);

      case NetworkEvent_FileCompleted(:final fileId, :final diskPath):
        debugPrint('[HOLLOW] File completed: $fileId at $diskPath');
        // Completed bytes reset the missing-file throttle, so a later stale file retries.
        _fileRequestLast.remove(fileId);
        _fileRequestAttempts.remove(fileId);
        ref.read(fileTransferProvider.notifier).onFileCompleted(
              fileId, diskPath);
        KeepAliveController.instance.onFileStored(fileId);
        _reloadChatForFile(fileId);
        // The emotes and GIFs cap; server media has its own budget in Rust.
        _enforceStorageCaps();

      case NetworkEvent_MediaEvicted(:final fileIds):
        ref.read(fileTransferProvider.notifier).forgetEvicted(fileIds);
        _reloadChatsForFiles(fileIds);
        ref.invalidate(storageBreakdownProvider);

      case NetworkEvent_FileFailed(:final fileId, :final error):
        debugPrint('[HOLLOW] File failed: $fileId — $error');
        if (error == 'auto_download_off') {
          // Auto-download gate decline (issue #41), not a real failure: pin the bubble
          // on its manual Download button so neither the Rust WS poll nor the Dart
          // WebRTC receive flips it into a spinner while the push is discarded.
          ref.read(fileTransferProvider.notifier).markDeclined(fileId);
        } else {
          final transfers = ref.read(fileTransferProvider.notifier);
          transfers.onFileFailed(fileId, error);
          final peer = transfers.sendPeerOf(fileId);
          // Named by its message id only when it is our own send that failed.
          unawaited(PickedCopies.largeSendFailed(fileId, peer));
          KeepAliveController.instance.onLargeSendFailed(fileId);
          // A large send ends minutes after the press (S7), so its chat may be
          // closed; an ordinary one says it on its card alone.
          if (transfers.isNotSent(fileId)) {
            showEventToast(
                notSentLine(error,
                    // The app opened to this one: which file, nobody recalls.
                    name: transfers.isRestored(fileId)
                        ? ref.read(fileTransferProvider)[fileId]?.fileName
                        : null,
                    friendName: () => peer == null
                        ? 'Your friend'
                        : displayNameFor(ref.read(profileProvider), peer)),
                kind: 'storage_node_send',
                type: HollowToastType.error);
          }
        }

      // One of our posts on its way to our storage node (S7).
      case NetworkEvent_FilePlacement(
            :final fileId, :final state, :final why, :final sent,
            :final total, :final nodeOnly):
        final before = ref.read(ownPlacementsProvider)[fileId];
        ref.read(ownPlacementsProvider.notifier).onEvent(
              fileId: fileId,
              state: state,
              why: why,
              sent: sent,
              total: total,
              nodeOnly: nodeOnly,
            );
        // An upload that moved says how our node is, too; its progress does not.
        if (before?.state != state || before?.why != why) {
          ref.read(storageNodeRevisionProvider.notifier).state++;
        }
        if (nodeOnly) {
          if (PickedCopies.hasLargeSends ||
              ref
                  .read(fileTransferProvider.notifier)
                  .preparingSends
                  .isNotEmpty) {
            unawaited(_largeSendStored(fileId));
          }
          final name = ref.read(fileTransferProvider)[fileId]?.fileName;
          KeepAliveController.instance.onNodeOnlyPlacement(
              fileId: fileId,
              fileName: name ?? '',
              state: state,
              sent: sent,
              total: total);
        }

      case NetworkEvent_LargePass(
            :final messageId, :final name, :final sent, :final total,
            :final done):
        if (!done) {
          ref
              .read(fileTransferProvider.notifier)
              .onSendPrepared(messageId, sent, total);
        } else {
          unawaited(_onPassOver(messageId));
        }
        KeepAliveController.instance.onLargePassEvent(
            messageId: messageId,
            name: name,
            sent: sent,
            total: total,
            done: done);

      // Honest file card states: why the bytes are not here yet, so the card can
      // say it instead of offering a button that would do nothing.
      case NetworkEvent_FileAvailability(
            :final fileId, :final state, :final peerId):
        debugPrint('[HOLLOW] File availability: $fileId — $state ($peerId)');
        ref
            .read(fileTransferProvider.notifier)
            .onFileAvailability(fileId, state, peerId);
        if (_heardFromNode.contains(state)) {
          ref.read(storageNodeRevisionProvider.notifier).state++;
        }
        if (state == FileAvailabilityState.expired) {
          // Rust stamped expired_at on our own row; reload so the message re-renders
          // from the DB as the expired card rather than a caption a rebuild could lose.
          _reloadChatForFile(fileId);
        }

      case NetworkEvent_ShardStored(:final serverId, :final contentId,
            fromPeer: _):
        ref.read(vaultStatusProvider.notifier).onShardStored(
              serverId, contentId);
      case NetworkEvent_ShardStoreAckReceived(:final serverId,
            :final contentId, shardIndex: _, :final success, error: _):
        ref.read(vaultStatusProvider.notifier).onShardAckReceived(
              serverId, contentId, success);
      case NetworkEvent_ShardStoreFailed():
        break;
      case NetworkEvent_ShardDeleted():
        break;
      case NetworkEvent_ShardReceived():
        break;
      case NetworkEvent_ShardRequestFailed():
        break;

      case NetworkEvent_VaultUploadProgress(:final serverId,
            :final contentId, :final phase, :final progress):
        ref.read(vaultStatusProvider.notifier).onUploadProgress(
              serverId, contentId, phase, progress);
      case NetworkEvent_VaultUploadComplete(:final serverId,
            :final contentId, channelId: _):
        ref.read(vaultStatusProvider.notifier).onUploadComplete(
              serverId, contentId);
      case NetworkEvent_VaultUploadFailed(:final serverId,
            :final contentId, :final error):
        ref.read(vaultStatusProvider.notifier).onUploadFailed(
              serverId, contentId, error);
      case NetworkEvent_VaultDownloadProgress(:final serverId,
            :final contentId, :final phase, :final progress):
        ref.read(vaultStatusProvider.notifier).onDownloadProgress(
              serverId, contentId, phase, progress);
      case NetworkEvent_VaultDownloadComplete(:final serverId,
            :final contentId, :final diskPath):
        ref.read(vaultStatusProvider.notifier).onDownloadComplete(
              serverId, contentId);
        ref.read(fileTransferProvider.notifier).onVaultDownloadComplete(
              contentId, diskPath);
        // Bridge to recovery pool: an active pool means recovery shard transfer.
        final activePool = ref.read(recoveryPoolProvider);
        if (activePool != null && activePool.isActive && activePool.serverId == serverId) {
          ref.read(recoveryPoolProvider.notifier).onFileRecovered(
                serverId, contentId, diskPath);
        }
      case NetworkEvent_VaultDownloadFailed(:final serverId,
            :final contentId, :final error):
        ref.read(vaultStatusProvider.notifier).onDownloadFailed(
              serverId, contentId, error);

      case NetworkEvent_RebalanceStarted(:final serverId, :final shardsToMove):
        ref.read(downloadManagerStateProvider.notifier)
            .onRebalanceStarted(serverId, shardsToMove);
      case NetworkEvent_RebalanceProgress(:final serverId, :final moved, :final total):
        ref.read(downloadManagerStateProvider.notifier)
            .onRebalanceProgress(serverId, moved, total);
      case NetworkEvent_RebalanceCompleted(:final serverId):
        ref.read(downloadManagerStateProvider.notifier)
            .onRebalanceCompleted(serverId);

      case NetworkEvent_KeyExchangeStarted(:final peerId):
        ref
            .read(connectionStatusProvider.notifier)
            .onKeyExchangeStarted(peerId);

      case NetworkEvent_KeyExchangeProgress(
            :final peerId, :final stage):
        ref
            .read(connectionStatusProvider.notifier)
            .onKeyExchangeProgress(peerId, stage);

      case NetworkEvent_VaultUploadReplicationFallback(
            :final serverId, :final contentId, :final online, :final needed):
        debugPrint('[HOLLOW] Vault upload fallback: $online online < $needed needed for $contentId in $serverId — using replication');

      case NetworkEvent_WebRtcSignal(
            :final peerId, :final signalType, :final payload, :final connId):
        ref.read(webRtcProvider.notifier).handleSignal(
              peerId, signalType, payload, connId);

      case NetworkEvent_WebRtcSendFile(
            :final peerId, :final transferId, :final filePath,
            :final totalSize, :final kind, :final shardIndex):
        ref.read(webRtcProvider.notifier).handleSendFile(
              peerId, transferId, filePath, totalSize.toInt(), kind, shardIndex);

      case NetworkEvent_SiblingCallState(
            :final device,
            :final active,
            :final kind,
            :final with_,
            :final channel,
            :final startedMs,
          ):
        ref.read(siblingCallProvider.notifier).apply(
              device: device,
              active: active,
              kind: kind,
              peer: with_,
              channel: channel,
              startedMs: startedMs.toInt(),
            );

      case NetworkEvent_DeviceKindsChanged():
        ref.read(deviceKindProvider.notifier).refresh();

      case NetworkEvent_ChannelHistoryPruned(:final channels):
        // Rows the history window or a server's retention deleted leave memory too, else
        // an open channel shows them on and never reaches its peek.
        final chats = ref.read(channelChatProvider.notifier);
        for (final c in channels) {
          chats.dropPruned(c.serverId, c.channelId, c.fromMs.toInt(), c.toMs.toInt(),
              whole: c.whole);
        }
        ref.invalidate(channelHistoryCoverageProvider);
        ref.invalidate(channelHistoryCheckProvider);

      case NetworkEvent_CallSignal(
            :final peerId, :final signalType, :final payload):
        // Multi-device: the relay reports the caller's DEVICE id, but the call UI
        // keys on the MASTER like every other per-person view, or a call from a
        // multi-device friend shows under a "different DM" than the conversation.
        final callMaster =
            ref.read(deviceLinkProvider).identityOf(peerId);
        ref.read(callProvider.notifier).handleCallSignal(
              callMaster, signalType, payload,
              fromDevice: peerId);

      case NetworkEvent_VoiceChannelJoined(
            :final serverId, :final channelId, :final peerId, :final isSelf):
        final vcNotifier = ref.read(voiceChannelProvider.notifier);
        final isNewArrival =
            vcNotifier.onPeerJoined(serverId, channelId, peerId);
        // Conferences are virtual servers ('conf:...') with no channel list, so
        // never touch the selected-channel providers for them.
        final isConferenceJoin = serverId.startsWith('conf:');
        // Self vs remote comes from RUST, never from comparing peerId to a local id:
        // the id is the ROUTABLE DEVICE form and every local guess has self-dialed.
        if (isSelf) {
          // Joining never moves the view (#110): a person in a text channel
          // stays there, and the surface that wants the stage opens it.
          // Moved here with the room on screen, the page before the first room stands.
          final selected = ref.read(selectedChannelProvider);
          if (!isConferenceJoin &&
              !(vcNotifier.movingTo == channelId && selected == channelId)) {
            vcNotifier.preVcChannelId = selected;
          }
          vcNotifier.onLocalJoined(serverId, channelId);
        } else {
          // Remote peer joined — initiate WebRTC if we're in the same channel.
          final vcState = ref.read(voiceChannelProvider);
          if (vcState.currentServerId == serverId &&
              vcState.currentChannelId == channelId) {
            vcNotifier.onRemotePeerJoined(peerId,
                isNewArrival: isNewArrival);
          }
        }

      case NetworkEvent_VoiceChannelLeft(
            :final serverId, :final channelId, :final peerId, :final isSelf):
        final vcNotifier = ref.read(voiceChannelProvider.notifier);
        vcNotifier.onPeerLeft(serverId, channelId, peerId);
        if (isSelf) {
          // Restore the channel selected before joining, falling back to the first text
          // channel. Conference leaves never touched channel selection.
          final next = vcNotifier.movingTo;
          if (next != null && ref.read(selectedChannelProvider) == channelId) {
            ref.read(selectedChannelProvider.notifier).state = next;
            vcNotifier.onLocalLeft();
            break;
          }
          if (!serverId.startsWith('conf:') &&
              ref.read(selectedChannelProvider) == channelId) {
            final cached = vcNotifier.preVcChannelId;
            // Without the room just left, which a mark may hide from here on.
            final shown = shownChannels(
                ref.read(ageGateProvider), ref.read(channelListProvider));
            ref.read(selectedChannelProvider.notifier).state =
                cached != null && shown.containsKey(cached)
                    ? cached
                    : firstTextChannelInLayout(
                        shown, ref.read(channelLayoutProvider));
          }
          vcNotifier.preVcChannelId = null;
          vcNotifier.onLocalLeft();
        } else {
          final vcState = ref.read(voiceChannelProvider);
          vcNotifier.onRemotePeerLeft(
            peerId,
            inOurChannel: vcState.currentServerId == serverId &&
                vcState.currentChannelId == channelId,
          );
        }

      case NetworkEvent_VoiceMoveAsked(
            :final serverId, :final from, :final to, :final by):
        ref
            .read(seatNoticeProvider.notifier)
            .onMoveAsked(serverId: serverId, from: from, to: to, by: by)
            .catchError((Object e) =>
                debugPrint('[HOLLOW-VC] the move failed: $e'));

      case NetworkEvent_VoiceChannelSignal(
            :final serverId, :final channelId, :final peerId,
            :final signalType, :final payload):
        ref.read(voiceChannelProvider.notifier).handleSignal(
              peerId, signalType, payload, serverId, channelId);

      // Media forwarder control plane: fwd_* frames from the forwarder's Olm-direct
      // lane. The provider gates on sender == the discovered forwarder + assignment.
      case NetworkEvent_ForwarderSignal(
            :final fromPeer, :final signalType, :final payload):
        ref
            .read(voiceChannelProvider.notifier)
            .handleForwarderSignal(fromPeer, signalType, payload);

      case NetworkEvent_ConferenceJoinRequestReceived(
            :final confId, :final peerId, :final displayName,
            :final avatarHash):
        ref.read(conferenceProvider.notifier).onJoinRequest(
              confId, peerId, displayName, avatarHash);

      case NetworkEvent_ConferenceJoinDenied(:final confId, :final reason):
        ref.read(conferenceProvider.notifier).onDenied(confId, reason);

      case NetworkEvent_ConferenceLobbyInfo(
            :final confId, :final hostPeerId, :final hostName,
            :final hostAvatarHash):
        ref.read(conferenceProvider.notifier).onLobbyInfo(
              confId, hostPeerId, hostName, hostAvatarHash);

      case NetworkEvent_ConferenceAdmitted(:final confId):
        unawaited(ref.read(conferenceProvider.notifier).onAdmitted(confId));

      case NetworkEvent_ConferenceChatMessage(
            :final confId, :final senderPeerId, :final text,
            :final timestamp):
        // Conference chat renders in the SAME ChannelChatPane under the RAM-only
        // 'conf:<id>:main' key: never persisted, never touches unread machinery.
        // The message id derives from sender+stamp so an optimistic echo dedups.
        ref.read(channelChatProvider.notifier).receiveMessage(
              conferenceServerId(confId),
              kConferenceChannelId,
              senderPeerId,
              text,
              timestamp.toInt(),
              'conf-$senderPeerId-$timestamp',
              '',
            );
        // The page marks a meeting chat seen like any channel, so a message
        // landing in front of the person must not draw the "new" line.
        final confActive = (Platform.isAndroid || Platform.isIOS)
            ? !ref.read(appLifecycleProvider).isBackground
            : ref.read(windowFocusedProvider);
        if (ref.read(windowVisibleProvider) && confActive) {
          ref.read(unreadMarkerProvider.notifier).noteLive(
              channelMarkerKey(conferenceServerId(confId), kConferenceChannelId),
              'conf-$senderPeerId-$timestamp');
        }

      case NetworkEvent_ConferenceEnded(:final confId, :final byPeerId):
        unawaited(
            ref.read(conferenceProvider.notifier).onEnded(confId, byPeerId));

      case NetworkEvent_ConferenceKicked(:final confId, :final byPeerId):
        unawaited(
            ref.read(conferenceProvider.notifier).onKicked(confId, byPeerId));

      case NetworkEvent_GossipConnect(:final peerId):
        ref.read(webRtcProvider.notifier).ensureConnection(peerId);

      case NetworkEvent_GossipDisconnect(:final peerId):
        ref.read(webRtcProvider.notifier).disconnectPeer(peerId);

      case NetworkEvent_GossipRelayFile(
            :final broadcastId, :final ttl, :final originPeerId,
            :final filePath, :final totalSize, :final kind,
            :final shardIndex, :final excludePeerId):
        ref.read(webRtcProvider.notifier).relayBroadcast(
          broadcastId: broadcastId,
          ttl: ttl,
          originPeerId: originPeerId,
          filePath: filePath,
          totalSize: totalSize.toInt(),
          kind: kind,
          shardIndex: shardIndex,
          excludePeerId: excludePeerId,
        );

      case NetworkEvent_GossipRelayOp(:final targets, :final payload):
        // Tier 2 scaling: fan a CRDT-op frame to mesh neighbors over data channels.
        ref.read(webRtcProvider.notifier).relayGossipOp(
              targets: targets,
              payload: Uint8List.fromList(payload),
            );

      case NetworkEvent_VoiceChannelModeChanged(
            :final serverId, :final channelId,
            :final mode, :final gossipNeighbors):
        ref.read(voiceChannelProvider.notifier).onModeChanged(
              serverId, channelId, mode, gossipNeighbors);

      case NetworkEvent_MlsEpochChanged(
            :final serverId, :final epoch, :final sframeKey, :final channelId):
        ref.read(voiceChannelProvider.notifier).onEpochChanged(
              serverId, epoch.toInt(), Uint8List.fromList(sframeKey),
              channelId: channelId);

      case NetworkEvent_RecoveryPoolCreated(:final serverId, :final inviteLink):
        ref.read(recoveryPoolProvider.notifier).onPoolCreated(serverId, inviteLink);
      case NetworkEvent_RecoveryPoolJoined(:final serverId):
        // Create pool state in pending mode — dashboard won't show until confirmed.
        ref.read(recoveryPoolProvider.notifier).onPoolJoinedPending(serverId);
      case NetworkEvent_RecoveryPoolJoinFailed(:final serverId, :final reason):
        debugPrint('[RECOVERY-POOL] Join failed for $serverId: $reason');
      case NetworkEvent_RecoveryPoolMemberJoined(:final serverId, :final peerId):
        ref.read(recoveryPoolProvider.notifier).onMemberJoined(serverId, peerId);
      case NetworkEvent_RecoveryPoolMemberLeft(:final serverId, :final peerId):
        ref.read(recoveryPoolProvider.notifier).onMemberLeft(serverId, peerId);
      case NetworkEvent_RecoveryPoolStatus(
            :final serverId, :final totalFiles, :final reconstructable,
            :final partial, :final noShards, :final progressPct):
        ref.read(recoveryPoolProvider.notifier).onStatus(
          serverId,
          totalFiles: totalFiles,
          reconstructable: reconstructable,
          partial: partial,
          noShards: noShards,
          progressPct: progressPct,
        );
      case NetworkEvent_RecoveryPoolShardTransferred():
        break; // Dashboard updates via status events.
      case NetworkEvent_RecoveryPoolFileRecovered(
            :final serverId, :final contentId, :final diskPath):
        ref.read(recoveryPoolProvider.notifier).onFileRecovered(serverId, contentId, diskPath);
      case NetworkEvent_RecoveryPoolStopped(:final serverId):
        ref.read(recoveryPoolProvider.notifier).onPoolStopped(serverId);
      case NetworkEvent_LicenseError(:final reason):
        ref.read(relayKeyFullProvider.notifier).state =
            reason == kLicenseKeyInUse;
        if (reason != kLicenseKeyNotFull) {
          ref.read(licenseErrorProvider.notifier).state = reason;
        }

      // The relay's operator refuses a server or meeting: it opens read-only.
      case NetworkEvent_ServerUnavailable(:final serverId):
        final denied = ref.read(relayDeniedServersProvider.notifier);
        denied.state = {...denied.state, serverId.toLowerCase()};
        leaveRefusedVoice(ref, serverId);

      case NetworkEvent_ServerAvailable(:final serverId):
        final stillDenied = ref.read(relayDeniedServersProvider.notifier);
        stillDenied.state = {...stillDenied.state}..remove(serverId.toLowerCase());

      case NetworkEvent_ServerElsewhere(
          :final serverId,
          :final relay,
          :final owned
        ):
        final elsewhere = ref.read(relayElsewhereServersProvider.notifier);
        final next = {...elsewhere.state};
        if (relay == null) {
          next.remove(serverId.toLowerCase());
        } else {
          next[serverId.toLowerCase()] = (relay: relay, owned: owned);
          leaveRefusedVoice(ref, serverId);
        }
        elsewhere.state = next;

      case NetworkEvent_RelayDenied(:final kind):
        ref.read(relayLoginDenialProvider.notifier).state = kind;

      case NetworkEvent_RelayClockOffset(:final offsetSecs):
        ref.read(clockSkewProvider.notifier).onOffset(offsetSecs?.toInt());

      case NetworkEvent_RoomBudgetUpdate(:final joined, :final limit):
        ref.read(roomBudgetProvider.notifier).state =
            RoomBudget(joined: joined, limit: limit);

      case NetworkEvent_RoomCapHit(:final room):
        debugPrint('[HOLLOW] Room cap hit: $room');
        final kind = room.startsWith('inbox:') ? 'Inbox' : 'Connection';
        showEventToast(
          '$kind limit reached. Try leaving unused servers.',
          kind: 'room_limit',
          type: HollowToastType.error,
        );

      case NetworkEvent_TwitchJoinRejected(:final serverId, :final reason):
        debugPrint('[HOLLOW] Twitch join rejected for $serverId: $reason');
        ref.read(pendingJoinsProvider.notifier).endJoining(serverId);
        final ctx = hollowNavigatorKey.currentContext;
        if (ctx == null) break;

        if (!ref.read(twitchAvailableProvider) &&
            (reason.startsWith('twitch_required:') ||
                reason.startsWith('twitch_failed:'))) {
          showTwitchElsewhereDialog(
            ctx,
            serverId: serverId,
            serverName: twitchReasonServerName(reason),
          );
        } else if (reason.startsWith('twitch_required:')) {
          // Format: "twitch_required:{channel_id}:{channel_name}:{server_name}:{min_follow_days}:{require_sub}"
          final parts = reason.split(':');
          final channelId = parts.length > 1 ? parts[1] : '';
          final channelName = parts.length > 2 ? parts[2] : '';
          final serverName = parts.length > 3 ? parts[3] : 'this server';
          final minFollowDays = parts.length > 4 ? int.tryParse(parts[4]) ?? 0 : 0;
          final requireSub = parts.length > 5 && parts[5] == 'true';
          // If dialog is already open (retry failed), route to it instead of opening a new one.
          final handled = handleTwitchJoinResult(success: false, error: 'Twitch verification required');
          if (!handled) {
            showTwitchJoinDialog(
              ctx,
              serverId: serverId,
              channelId: channelId,
              channelName: channelName,
              serverName: serverName,
              minFollowDays: minFollowDays,
              requireSub: requireSub,
            );
          }
        } else if (reason.startsWith('twitch_failed:')) {
          // Format: "twitch_failed:{channel_name}:{server_name}:{human reason}"
          final parts = reason.split(':');
          final humanReason = parts.length > 3 ? parts.sublist(3).join(':') : reason;
          final handled = handleTwitchJoinResult(success: false, error: humanReason);
          if (!handled) {
            showTwitchJoinDialog(
              ctx,
              serverId: serverId,
              channelId: '',
              channelName: parts.length > 1 ? parts[1] : '',
              serverName: parts.length > 2 ? parts[2] : 'this server',
              minFollowDays: 0,
              requireSub: false,
              failureReason: humanReason,
            );
          }
        } else if (reason.startsWith('twitch_owner_offline:')) {
          final serverName = reason.substring('twitch_owner_offline:'.length);
          final msg = 'Server owner of $serverName is offline. Owner-verified servers require the owner to be online to accept joins. Try again later.';
          final handled = handleTwitchJoinResult(success: false, error: msg);
          if (!handled) {
            showEventToast(msg, kind: 'join_refused', type: HollowToastType.error);
          }
        } else if (reason.startsWith('server_private:')) {
          // Format: "server_private:{server_name}"
          final serverName = reason.substring('server_private:'.length);
          final handled = handleTwitchJoinResult(
              success: false, error: 'This server is private.');
          if (!handled) {
            showJoinRejectedDialog(
              ctx,
              title: 'Server is private',
              message:
                  '${serverName.isEmpty ? 'This server' : '“$serverName”'} is '
                  'private and doesn\'t accept new members.',
            );
          }
        } else if (reason.startsWith('server_full:')) {
          final full = serverFullReason(reason);
          final serverName = full.name;
          final max = full.max == null
              ? ''
              : '${full.max} ${full.max == 1 ? 'member' : 'members'}';
          final handled = handleTwitchJoinResult(
              success: false, error: 'This server is full.');
          if (!handled) {
            showJoinRejectedDialog(
              ctx,
              title: 'Server is full',
              message:
                  '${serverName.isEmpty ? 'This server' : '“$serverName”'} has '
                  'reached its member limit${max.isEmpty ? '' : ' ($max)'}.',
            );
          }
        } else if (reason == 'invite_outdated' ||
            reason == 'invite_reset' ||
            reason == 'join_withdrawn' ||
            reason == 'rejoin_limit') {
          final msg = pendingJoinReasonText(reason);
          final handled = handleTwitchJoinResult(success: false, error: msg);
          if (!handled) {
            showEventToast(msg, kind: 'join_refused', type: HollowToastType.error);
          }
        } else if (reason.startsWith('nsfw_confirm:')) {
          // Format: "nsfw_confirm:{server_name}". A consent gate, not a rejection.
          final serverName = reason.substring('nsfw_confirm:'.length);
          if (!ref.read(ageGateProvider).allowedHere) {
            // A phone that hides age-restricted servers never consents to one.
            Future.sync(() => discardPendingJoin(serverId)).catchError((_) {});
            showAgeRestrictedJoinDialog(ctx, ref.read(ageGateModeProvider));
            break;
          }
          showNsfwConfirmDialog(
            ctx,
            serverName: serverName.isEmpty ? 'This server' : serverName,
            onProceed: () =>
                crdt_api.joinServer(serverId: serverId, nsfwConfirmed: true),
          ).then((joined) {
            // The ask stays open under the question: declining ends it.
            if (!joined) {
              Future.sync(() => discardPendingJoin(serverId)).catchError((_) {});
            } else if (ref.read(ageGateModeProvider) == AgeGateMode.desktop) {
              _offerPhonesAfterJoin = serverId;
            }
          });
        } else {
          final handled = handleTwitchJoinResult(success: false, error: reason);
          if (!handled) {
            showEventToast(reason, kind: 'join_refused', type: HollowToastType.error);
          }
        }

      case NetworkEvent_OverlayLookReceived() ||
            NetworkEvent_OverlayPersonRemoved() ||
            NetworkEvent_OverlayFieldChanged() ||
            NetworkEvent_OverlayPortChanged() ||
            NetworkEvent_OverlayStreamsChanged():
        applyOverlayEvent(ref.read, event);

      // Storage node offers and our node (S8): every view re-reads; a new
      // offer also notifies, the way a message from that friend would.
      case NetworkEvent_NodeOfferReceived(:final owner):
        ref.read(storageNodeRevisionProvider.notifier).state++;
        _notifyNodeOffer(owner);

      case NetworkEvent_NodeLinkChanged() ||
            NetworkEvent_OwnNodeChanged() ||
            NetworkEvent_NodeForeignOffer():
        ref.read(storageNodeRevisionProvider.notifier).state++;

    }
    } catch (e, st) {
      debugPrint('[HOLLOW] Unhandled dispatch error: $e\n$st');
    }
  }

  /// A friend's storage node offer notifies like their message would (DM
  /// mute, App Lock and the OS surfaces included), unless their chat is in
  /// front of the person, where the note itself shows.
  void _notifyNodeOffer(String owner) {
    if (ref.read(peerBlockedProvider(owner))) return;
    final windowVisible = ref.read(windowVisibleProvider);
    final appActive = (Platform.isAndroid || Platform.isIOS)
        ? !ref.read(appLifecycleProvider).isBackground
        : ref.read(windowFocusedProvider);
    final viewing = windowVisible &&
        appActive &&
        ref.read(selectedPeerProvider) == owner &&
        ref.read(selectedServerProvider) == null;
    if (viewing) return;
    ref
        .read(systemNotificationProvider.notifier)
        .notifyDm(
            fromPeerId: owner,
            text: kNodeOfferNotificationBody,
            replyToMid: null)
        .catchError((_) {});
  }

  /// Per-file throttle for the missing-file sweeps: a request that produced no
  /// bytes must not re-fire on every chat open. RAM-only, cleared on
  /// FileCompleted; every answered ask re-streams the FULL file both ways.
  static final Map<String, DateTime> _fileRequestLast = {};
  static final Map<String, int> _fileRequestAttempts = {};
  static const _fileRequestCooldown = Duration(minutes: 10);
  static const _fileRequestMaxAttempts = 3;

  /// Returns true when this file id should NOT be requested right now.
  /// Records the attempt otherwise.
  bool _throttleFileRequest(String fileId) {
    final now = DateTime.now();
    final last = _fileRequestLast[fileId];
    if (last != null && now.difference(last) < _fileRequestCooldown) {
      return true;
    }
    final attempts = _fileRequestAttempts[fileId] ?? 0;
    if (attempts >= _fileRequestMaxAttempts) return true;
    _fileRequestLast[fileId] = now;
    _fileRequestAttempts[fileId] = attempts + 1;
    return false;
  }

  /// The peer_ids of OUR OWN other (sibling) devices currently online. A sibling
  /// is a valid P2P source for any file we're missing (same `file_id` on its own
  /// disk), used as a fallback when the conversation peer is offline. Empty on a
  /// single-device install.
  List<String> _onlineSiblingDevices() {
    final myMaster = ref.read(identityProvider).peerId ?? '';
    if (myMaster.isEmpty) return const [];
    final links = ref.read(deviceLinkProvider);
    final peers = ref.read(peersProvider);
    final out = <String>[];
    for (final devicePeerId in peers.keys) {
      // Online device that resolves to our master, but isn't *us*.
      if (devicePeerId != myMaster &&
          links.identityOf(devicePeerId) == myMaster) {
        out.add(devicePeerId);
      }
    }
    return out;
  }

  /// Public entry: re-request missing DM file bytes when a thread is opened.
  /// Closes the gap where a file whose LIVE WebRTC transfer failed is never
  /// retried. Sourced from the friend AND our own online sibling devices.
  Future<void> requestMissingDmFilesOnOpen(String peerId) =>
      _requestMissingFilesForDm(peerId);

  /// Request missing files after DM sync, scoped to THIS conversation: the
  /// account-global sweep leaked unrelated file ids to the DM peer.
  Future<void> _requestMissingFilesForDm(String peerId) async {
    await Future.delayed(const Duration(seconds: 1));
    try {
      // The sweep IS the auto-download for offline-sent files (#41), so it takes
      // only what the setting takes: nothing over the threshold, nothing at all
      // when it is off, voice notes exempt. Rust holds a storage-node fill to the
      // same rule (R-SN-22); a bigger file waits for its Download tap.
      final mb = effectiveAutoDownloadMbRead(ref, 'dm:$peerId');
      final candidates =
          await storage_api.getMissingFileIdsForDm(peerId: peerId);
      final missingIds = <String>[];
      for (final id in candidates) {
        final info = await storage_api.getFileMetadata(fileId: id);
        if (info != null &&
            dmSweepKeeps(
              name: info.fileName,
              ext: info.fileExt,
              sizeBytes: info.sizeBytes.toInt(),
              thresholdMb: mb,
            )) {
          missingIds.add(id);
        }
      }
      if (missingIds.isEmpty) return;
      // ONE source per sweep: the conversation peer when reachable, else an online
      // sibling that backfilled the file. NEVER both in parallel: each holder
      // re-encrypts with its OWN AES key so a second stream can only fail decrypt,
      // and a duplicate full-byte stream counts against the relay budget twice.
      final links = ref.read(deviceLinkProvider);
      final onlinePeers = ref.read(peersProvider);
      final friendOnline = onlinePeers.keys
          .any((d) => d == peerId || links.identityOf(d) == peerId);
      final siblings = _onlineSiblingDevices();
      final source =
          friendOnline ? peerId : (siblings.isEmpty ? null : siblings.first);
      if (source == null) return;
      final activeTransfers = ref.read(fileTransferProvider);
      final toRequest = missingIds.where((id) {
        final t = activeTransfers[id];
        return t == null || (!t.isDownloading && !t.isComplete);
      }).where((id) => !_throttleFileRequest(id)).toList();
      if (toRequest.isEmpty) return;
      debugPrint('[HOLLOW] ${toRequest.length} missing DM files, '
          'requesting from ${friendOnline ? "friend" : "sibling"}');
      for (final fileId in toRequest) {
        try {
          await requestFileFromPeer(
            fileId: fileId,
            peerId: source,
            chunks: [],
            explicit: false,
          );
        } catch (_) {}
        await Future.delayed(const Duration(milliseconds: 100));
      }
    } catch (e) {
      debugPrint('[HOLLOW] Failed to request missing DM files: $e');
    }
  }

  /// Enforce the emotes and GIFs cap after a download. Server media has its own
  /// budget, enforced in Rust. Best-effort.
  void _enforceStorageCaps() {
    final assetCap = ref.read(assetCacheCapProvider).valueOrNull ?? 512;
    storage_api
        .enforceStorageCaps(assetCapMb: BigInt.from(assetCap))
        .then<void>((freed) {
      if (freed > BigInt.zero) {
        debugPrint('[HOLLOW-STORAGE] cap enforcement freed $freed bytes');
      }
    }).catchError((Object e) {
      debugPrint('[HOLLOW-STORAGE] enforceStorageCaps failed: $e');
    });
  }

  /// A node started, in a new run or again inside this one, and nothing yet
  /// says where the large sends before it stand. Those Rust holds a row for go
  /// on or were not sent, as it says; any other one this run was preparing has
  /// its post by now, which only Rust can say (a chat's newest page may not
  /// reach it), or was not sent. Nothing is claimed about what cannot be read.
  Future<void> settleInterruptedSends() async {
    final transfers = ref.read(fileTransferProvider.notifier);
    final preparing = transfers.preparingSends;
    final List<node_api.LargeSendFfi> rows;
    try {
      rows = await node_api.storageNodeLargeSends();
    } catch (e) {
      debugPrint('[HOLLOW] Failed to read the unfinished large sends: $e');
      return;
    }
    var lost = false;
    final held = <String>{};
    final chats = <String>{};
    for (final row in rows) {
      final id = row.messageId;
      held.add(id);
      chats.add(row.peerId);
      if (row.failed != null && transfers.isPreparing(id)) {
        KeepAliveController.instance.onLargeSendFailed(id);
        lost = true;
      }
      PickedCopies.restoreLargeSend(id,
          path: row.path, peer: row.peerId, failed: row.failed != null);
      transfers.restoreSend(row);
    }
    final posted = <String>{};
    for (final mid in preparing) {
      final peer = transfers.sendPeerOf(mid);
      if (held.contains(mid) || peer == null || !transfers.isPreparing(mid)) {
        continue;
      }
      try {
        if (await node_api.storageNodeLargeSendStored(messageId: mid)) {
          posted.add(peer);
          continue;
        }
      } catch (e) {
        debugPrint('[HOLLOW] Failed to look for the post of $mid: $e');
        continue;
      }
      transfers.onFileFailed(mid, 'the node stopped');
      KeepAliveController.instance.onLargeSendFailed(mid);
      await PickedCopies.largeSendFailed(mid, peer);
      lost = true;
    }
    for (final peer in {...chats, ...posted}) {
      if (posted.contains(peer) || ref.read(chatProvider).containsKey(peer)) {
        await ref.read(chatProvider.notifier).loadHistory(peer);
      }
    }
    if (lost) {
      showEventToast(kFileNotSent,
          kind: 'storage_node_send', type: HollowToastType.error);
    }
  }

  /// Our large send [messageId] has no pass any more. One Rust still holds and
  /// does not work on waits for the connection. When Rust holds no row, its
  /// chat is loaded again: the post takes the card's place, or the send was
  /// ended (its friend removed or blocked, its card deleted) and the card goes.
  /// A failure is told by its own event.
  Future<void> _onPassOver(String messageId) async {
    final transfers = ref.read(fileTransferProvider.notifier);
    final peer = transfers.sendPeerOf(messageId);
    if (peer == null || !transfers.isPreparing(messageId)) return;
    try {
      final rows = await node_api.storageNodeLargeSends();
      for (final row in rows) {
        if (row.messageId != messageId) continue;
        if (row.failed == null && !row.running) transfers.onSendWaits(messageId);
        return;
      }
      transfers.noteKept(messageId);
      await ref.read(chatProvider.notifier).loadHistory(peer);
    } catch (e) {
      debugPrint('[HOLLOW] Failed to settle an ended large send: $e');
    }
  }

  /// A post our storage node carries is stored and on its way there: once the
  /// chat shows it, it is no longer being prepared and the picker's plain copy
  /// behind it goes.
  Future<void> _largeSendStored(String fileId) async {
    try {
      final info = await storage_api.getFileMetadata(fileId: fileId);
      final mid = info?.messageId;
      final transfers = ref.read(fileTransferProvider.notifier);
      if (info == null ||
          mid == null ||
          !(PickedCopies.readsForLargeSend(mid) ||
              transfers.isPreparing(mid))) {
        return;
      }
      if (!await ref.read(chatProvider.notifier).loadHistory(info.contextId)) {
        return;
      }
      transfers.forgetSend(mid);
      await PickedCopies.largeSendOver(mid);
    } catch (e) {
      debugPrint('[HOLLOW] Failed to settle a stored large send: $e');
    }
  }

  /// [_reloadChatForFile] for a batch, each conversation once.
  Future<void> _reloadChatsForFiles(List<String> fileIds) async {
    final seen = <String>{};
    for (final fileId in fileIds) {
      try {
        final info = await storage_api.getFileMetadata(fileId: fileId);
        if (info == null || !seen.add('${info.contextType}|${info.contextId}')) continue;
        await _reloadChatForFile(fileId);
      } catch (e) {
        debugPrint('[HOLLOW] Failed to reload chat for file $fileId: $e');
      }
    }
  }

  Future<void> _reloadChatForFile(String fileId) async {
    try {
      final fileInfo = await storage_api.getFileMetadata(fileId: fileId);
      if (fileInfo == null) return;
      if (fileInfo.contextType == 'dm') {
        final chats = ref.read(chatProvider.notifier);
        await chats.loadHistory(fileInfo.contextId);
        final mid = fileInfo.messageId;
        if (mid != null) {
          await chats.refreshFile(fileInfo.contextId, mid, fileId);
        }
      } else if (fileInfo.contextType == 'channel') {
        // contextId is "serverId:channelId"
        final parts = fileInfo.contextId.split(':');
        if (parts.length == 2) {
          final chats = ref.read(channelChatProvider.notifier);
          await chats.loadHistory(parts[0], parts[1]);
          final mid = fileInfo.messageId;
          if (mid != null) {
            await chats.refreshFile(parts[0], parts[1], mid, fileId);
          }
        }
      }
    } catch (e) {
      debugPrint('[HOLLOW] Failed to reload chat for file $fileId: $e');
    }
  }

  bool get _appActive => (Platform.isAndroid || Platform.isIOS)
      ? !ref.read(appLifecycleProvider).isBackground
      : ref.read(windowFocusedProvider);

  /// [inSight]: what came in is on screen where the person reads, at the bottom or not.
  bool _isViewingDm(String dmMaster, {bool inSight = false}) =>
      ref.read(windowVisibleProvider) &&
      _appActive &&
      ref.read(selectedPeerProvider) == dmMaster &&
      ref.read(selectedServerProvider) == null &&
      (inSight || ref.read(chatAtBottomProvider));

  /// Per person, the words of the newest DM banner still being read.
  final _dmBannerWords = <String, Future<String>>{};

  /// Notify a DM. Banners of one person keep the order of their messages, because the
  /// last one is what a collapsed banner shows.
  /// Not [shown]: having the chat open is no reason to stay silent.
  Future<void> _notifyDm(String peerId, String body, String replyToMid,
      String messageId, {required bool shown}) async {
    final before = _dmBannerWords[peerId];
    if (before != null || _loneFileId(body) != null) {
      final words = Future.wait([?before, _bannerWords(body)])
          .then((all) => all.last);
      _dmBannerWords[peerId] = words;
      body = await words;
      if (identical(_dmBannerWords[peerId], words)) {
        _dmBannerWords.remove(peerId);
      }
      // Opened while the card was read.
      if (shown && _isViewingDm(peerId)) return;
    }
    await ref.read(systemNotificationProvider.notifier).notifyDm(
          fromPeerId: peerId,
          text: body,
          replyToMid: replyToMid,
          messageId: messageId,
          outOfSight: !shown,
        );
  }

  String? _loneFileId(String body) {
    final file = fileTokenRegex.matchAsPrefix(body);
    return file != null && file.end == body.length ? file.group(1) : null;
  }

  /// A lone photo reads "Photo", as a push wake's banner does: the event names only the
  /// file, and its card is on disk by then for a photo sent while this device slept.
  /// Never throws, and a slow read gives up: neither may cost a banner.
  Future<String> _bannerWords(String body) async {
    final fileId = _loneFileId(body);
    if (fileId == null) return body;
    try {
      final info = await storage_api
          .getFileMetadata(fileId: fileId)
          .timeout(const Duration(seconds: 2));
      if (info == null || !info.isImage) return body;
      return messagePreviewText(body,
          attachment: FileAttachment(
            fileId: info.fileId,
            fileName: info.fileName,
            fileExt: info.fileExt,
            mimeType: info.mimeType,
            sizeBytes: info.sizeBytes.toInt(),
            isImage: true,
            totalChunks: info.chunkCount,
          ));
    } catch (_) {
      return body;
    }
  }

  /// Resolve channel name and show notification. `isMention` is the ONE
  /// authoritative mention decision, computed at the event gate (#42).
  /// A sibling read further than this device (#80): move the pointers, then
  /// retire whatever notification surface those conversations still hold.
  Future<void> _applyRemoteReadMarkers(List<ReadMarkerEntry> markers) async {
    final applied = await ref
        .read(unreadProvider.notifier)
        .applyRemoteReadMarkers(markers);
    final mobile = Platform.isAndroid || Platform.isIOS;
    for (final m in applied) {
      if (m.key.startsWith('dm:')) {
        final peer = m.key.substring(3);
        ref.read(systemNotificationProvider.notifier).dismissDm(peer);
        if (mobile) push.dismissPeerNotification(peer).catchError((_) {});
      } else if (m.key.startsWith('ch:')) {
        final rest = m.key.substring(3);
        final i = rest.indexOf(':');
        if (i <= 0) continue;
        final sid = rest.substring(0, i);
        final cid = rest.substring(i + 1);
        ref.read(systemNotificationProvider.notifier).dismissChannel(sid, cid);
        if (mobile) {
          push.dismissChannelNotification(sid, cid).catchError((_) {});
        }
      }
    }
  }

  /// Recounts a server from the list Rust just gave. A channel that list marks
  /// NSFW waits for the switch even when the hidden set has not heard of it yet.
  void _recountUnread(String serverId, List<crdt_api.ChannelFfi> channels) {
    final show = ref.read(ageGateProvider).showNsfwChannels;
    ref.read(unreadProvider.notifier).recomputeServerUnread(
        serverId, [for (final c in channels) c.channelId],
        notCounted: {
          for (final c in channels)
            if (!show && c.nsfw) c.channelId,
        });
  }

  Future<void> _notifyChannelWithName(String serverId, String channelId,
      String fromPeer, String text, bool isMention, String messageId) async {
    String? chName = ref.read(channelListProvider)[channelId]?.name;
    if (chName == null) {
      try {
        final channels =
            await crdt_api.getServerChannels(serverId: serverId);
        chName = channels
            .where((c) => c.channelId == channelId)
            .firstOrNull
            ?.name;
      } catch (_) {}
    }
    ref.read(systemNotificationProvider.notifier).notifyChannel(
          serverId: serverId,
          channelId: channelId,
          fromPeerId: fromPeer,
          text: text,
          isMention: isMention,
          channelName: chName,
          messageId: messageId,
        );
  }

  /// When a session is (re-)established with a peer, clear "Sync failed" for
  /// servers where that peer is a member and re-trigger sync for the active channel.
  void _clearFailedSyncForPeer(String peerId) {
    final syncStatuses = ref.read(syncStatusProvider);
    final servers = ref.read(serverListProvider);

    for (final serverId in servers.keys) {
      final status = syncStatuses[serverId];
      if (status != ServerSyncStatus.failed) continue;

      final membersAsync = ref.read(serverMembersProvider(serverId));
      final isMember = membersAsync.whenOrNull(
        data: (members) => members.any((m) => m.peerId == peerId),
      ) ?? false;

      if (isMember) {
        ref.read(syncStatusProvider.notifier).setStatus(
            serverId, ServerSyncStatus.idle);

        final selectedServer = ref.read(selectedServerProvider);
        final selectedChannel = ref.read(selectedChannelProvider);
        if (selectedServer == serverId && selectedChannel != null) {
          // .catchError, not try/catch: the call is fire-and-forget, so an async
          // rejection would escape a sync try/catch into the zone crash handler.
          requestChannelSync(
            serverId: serverId,
            channelId: selectedChannel,
          ).catchError((_) {});
        }
      }
    }
  }
}

final eventStreamProvider =
    NotifierProvider<EventStreamNotifier, bool>(EventStreamNotifier.new);

/// Whether the DM sync sweep may pull a missing file: the sweep is the
/// auto-download, so it takes a file the setting takes (at most [thresholdMb]
/// MiB; nothing when it is 0) or a genuine voice note. The sender picks the
/// name, so name, extension and size must all agree for the voice exemption.
bool dmSweepKeeps({
  required String name,
  required String ext,
  required int sizeBytes,
  required int thresholdMb,
}) {
  if (isGenuineVoiceNote(voice: true, name: name, ext: ext, sizeBytes: sizeBytes)) {
    return true;
  }
  return thresholdMb > 0 && sizeBytes <= thresholdMb * 1024 * 1024;
}
