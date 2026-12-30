import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/message_preview.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/duress_provider.dart';
import 'package:hollow/src/core/providers/member_panel_provider.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart' show ProviderRead;
import 'package:hollow/src/core/services/desktop_notification_service.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/push_notification_service.dart'
    as push;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:window_manager/window_manager.dart';

/// A single message within a notification card.
class NotificationMessage {
  final String senderPeerId;
  final String senderName;
  final String text;
  final DateTime timestamp;

  /// It landed further up in its conversation than the screen shows, so having that
  /// conversation open does not mean it was seen.
  final bool outOfSight;

  const NotificationMessage({
    required this.senderPeerId,
    required this.senderName,
    required this.text,
    required this.timestamp,
    this.outOfSight = false,
  });
}

/// A notification card — groups messages from the same source.
class NotificationCard {
  final String sourceKey;
  final String title;
  final String avatarId;
  final bool isDm;
  final String? serverId;
  final String? channelId;
  final String? peerId;
  final List<NotificationMessage> messages;
  final DateTime createdAt;

  NotificationCard({
    required this.sourceKey,
    required this.title,
    required this.avatarId,
    required this.isDm,
    this.serverId,
    this.channelId,
    this.peerId,
    List<NotificationMessage>? messages,
    DateTime? createdAt,
  }) : messages = messages ?? [],
       createdAt = createdAt ?? DateTime.now();

  NotificationCard withMessages(List<NotificationMessage> kept) =>
      NotificationCard(
        sourceKey: sourceKey,
        title: title,
        avatarId: avatarId,
        isDm: isDm,
        serverId: serverId,
        channelId: channelId,
        peerId: peerId,
        messages: kept,
        createdAt: createdAt,
      );

  NotificationCard withMessage(NotificationMessage msg) {
    final updated = List<NotificationMessage>.from(messages)..add(msg);
    if (updated.length > 5) {
      updated.removeRange(0, updated.length - 5);
    }
    return NotificationCard(
      sourceKey: sourceKey,
      title: title,
      avatarId: avatarId,
      isDm: isDm,
      serverId: serverId,
      channelId: channelId,
      peerId: peerId,
      messages: updated,
      createdAt: createdAt,
    );
  }
}

/// The OS notification surfaces, behind a provider so a test can see what a
/// locked device would be shown.
class OsNotificationSink {
  const OsNotificationSink();

  bool get isMobile => Platform.isAndroid || Platform.isIOS;

  Future<void> mobileDm({
    required String personKey,
    required String displayName,
    required String messageId,
    required String text,
    Uint8List? avatarBytes,
  }) => push.showLocalDmNotification(
    personKey: personKey,
    displayName: displayName,
    messageId: messageId,
    text: text,
    avatarBytes: avatarBytes,
  );

  Future<void> mobileChannel({
    required String serverId,
    required String channelId,
    required String serverName,
    required String channelName,
    required String senderName,
    required String messageId,
    required String text,
  }) => push.showLocalChannelNotification(
    serverId: serverId,
    channelId: channelId,
    serverName: serverName,
    channelName: channelName,
    senderName: senderName,
    messageId: messageId,
    text: text,
  );

  Future<void> desktopDm({
    required String sourceKey,
    required String title,
    required String body,
    Uint8List? avatarBytes,
  }) => DesktopNotificationService.instance.showDm(
    sourceKey: sourceKey,
    title: title,
    body: body,
    avatarBytes: avatarBytes,
  );

  Future<void> desktopChannel({
    required String serverId,
    required String channelId,
    required String title,
    required String body,
    Uint8List? avatarBytes,
  }) => DesktopNotificationService.instance.showChannel(
    serverId: serverId,
    channelId: channelId,
    title: title,
    body: body,
    avatarBytes: avatarBytes,
  );

  /// Takes back the DM notifications keyed by any of [ids].
  Future<void> withdrawPerson(Set<String> ids) => isMobile
      ? push.withdrawPersonNotifications(ids)
      : DesktopNotificationService.instance.withdrawDm(ids);

  /// Takes back what a channel posted.
  Future<void> withdrawChannel(String serverId, String channelId) => isMobile
      ? push.dismissChannelNotification(serverId, channelId)
      : DesktopNotificationService.instance
          .withdrawChannel(serverId, channelId);

  /// The one notification App Lock allows: no name, no text, no reply.
  Future<void> hidden() => isMobile
      ? push.showHiddenNotification()
      : DesktopNotificationService.instance.showHidden();

  /// The same for a move to another voice room: only that it changed.
  Future<void> hiddenMove() => isMobile
      ? push.showHiddenMoveNotification()
      : DesktopNotificationService.instance.showHiddenMove();
}

final osNotificationSinkProvider = Provider<OsNotificationSink>(
  (_) => const OsNotificationSink(),
);

/// Manages notifications — in-app overlay cards when window is visible,
/// native OS notifications when window is hidden (tray mode).
class SystemNotificationNotifier extends Notifier<List<NotificationCard>> {
  bool _nativeInitialized = false;

  /// The OS notification picture per peer id, kept until that person's
  /// profile changes ([forgetAvatar]), so a burst of messages asks once.
  final Map<String, ({Uint8List? bytes, DateTime at})> _avatarCache = {};

  /// Bumped by [forgetAvatar]: a read that started before it keeps nothing.
  int _avatarEpoch = 0;

  /// How long a miss (no picture, a failed read) stands before the next
  /// notification asks again: no event follows a picture that was only late.
  static const avatarMissRetry = Duration(seconds: 30);
  static const _avatarCacheCap = 256;

  @visibleForTesting
  DateTime Function() clock = DateTime.now;

  @override
  List<NotificationCard> build() => [];

  /// Initialize native notifications. Call once at startup.
  Future<void> init() async {
    if (_nativeInitialized) return;
    if (!DesktopNotificationService.isSupported) return;
    try {
      await DesktopNotificationService.instance.init();
      _nativeInitialized = true;
    } catch (e) {
      debugPrint('[HOLLOW] Failed to init desktop notifications: $e');
    }
  }

  /// The avatar an OS notification may carry for a peer id, cached: the
  /// push profile's PNG that Rust drew, the same source as the push banner. An
  /// OS decoder never sees a peer's own bytes, so no raw image getter here.
  Future<Uint8List?> _avatarFor(String id) async {
    final hit = _avatarCache[id];
    if (hit != null &&
        (hit.bytes != null || clock().difference(hit.at) < avatarMissRetry)) {
      return hit.bytes;
    }
    final epoch = _avatarEpoch;
    network_api.PushProfile? profile;
    try {
      profile = await network_api.getPushProfile(peerId: id, withAvatar: true);
    } catch (_) {}
    final bytes = profile?.avatarBytes;
    // A picture Rust has not drawn yet is no answer: the next banner asks.
    if (epoch == _avatarEpoch && profile?.avatarPending != true) {
      _avatarCache.remove(id);
      // A busy server's senders come and go; a dropped picture is asked again.
      if (_avatarCache.length >= _avatarCacheCap) {
        _avatarCache.remove(_avatarCache.keys.first);
      }
      _avatarCache[id] = (bytes: bytes, at: clock());
    }
    return bytes;
  }

  /// Drops the cached picture of [peerId]'s person, under any of their ids, so
  /// the next notification shows the one they have now.
  void forgetAvatar(String peerId) {
    _avatarEpoch++;
    final links = ref.read(deviceLinkProvider);
    final who = links.identityOf(peerId);
    _avatarCache.removeWhere(
      (id, _) => id == peerId || links.identityOf(id) == who,
    );
  }

  /// Show a notification for a new DM message.
  Future<void> notifyDm({
    required String fromPeerId,
    required String text,
    required String? replyToMid,
    String? messageId,
    bool outOfSight = false,
  }) async {
    final notifSettings = ref.read(notificationSettingsProvider.notifier);
    if (!notifSettings.isDmEnabled(fromPeerId)) {
      notifLog('DM suppressed — notifications muted for this conversation');
      return;
    }

    final profiles = ref.read(profileProvider);
    final senderName = displayNameFor(profiles, fromPeerId);
    // Every surface below is a one-line preview, so the wire tokens go here
    // once rather than in each of the four of them.
    text = messagePreviewText(text);

    final sink = ref.read(osNotificationSinkProvider);
    // Mobile: route by lifecycle. Backgrounded-but-connected gets a real OS
    // banner, since in-app banners can't draw while backgrounded.
    if (sink.isMobile) {
      final lifecycle = ref.read(appLifecycleProvider);
      if (lifecycle.isBackground) {
        if (!_contentAllowed(mobile: true)) {
          await sink.hidden();
          return;
        }
        final avatar = await _avatarFor(fromPeerId);
        await sink.mobileDm(
          personKey: fromPeerId,
          displayName: senderName,
          messageId: messageId ?? '',
          text: text,
          avatarBytes: avatar,
        );
        return;
      }
      // Foreground on mobile: the in-app card path below.
      _addMessage(
        sourceKey: fromPeerId,
        title: senderName,
        avatarId: fromPeerId,
        isDm: true,
        peerId: fromPeerId,
        message: NotificationMessage(
          senderPeerId: fromPeerId,
          senderName: senderName,
          text: text,
          timestamp: DateTime.now(),
          outOfSight: outOfSight,
        ),
      );
      return;
    }

    if (!_contentAllowed(mobile: false)) {
      await sink.hidden();
      return;
    }
    if (await _useNativeToast()) {
      final avatar = await _avatarFor(fromPeerId);
      sink.desktopDm(
        sourceKey: fromPeerId,
        title: senderName,
        body: text,
        avatarBytes: avatar,
      );
    } else {
      _addMessage(
        sourceKey: fromPeerId,
        title: senderName,
        avatarId: fromPeerId,
        isDm: true,
        peerId: fromPeerId,
        message: NotificationMessage(
          senderPeerId: fromPeerId,
          senderName: senderName,
          text: text,
          timestamp: DateTime.now(),
        ),
      );
    }
  }

  /// Show a notification for a new channel message. `isMention` is computed ONCE
  /// at the event gate and passed in: this method used to re-derive it from a
  /// drifted copy whose `replyToMid != null` tautology neutered "Mentions only" (#42).
  Future<void> notifyChannel({
    required String serverId,
    required String channelId,
    required String fromPeerId,
    required String text,
    required bool isMention,
    String? channelName,
    String? messageId,
  }) async {
    // A phone that hides age-restricted servers shows nothing for one, nor for a
    // server it does not list yet.
    final gate = ref.read(ageGateProvider);
    if (gate.hidden.contains(serverId) ||
        (!gate.allowedHere &&
            !ref.read(serverListProvider).containsKey(serverId))) {
      notifLog('channel suppressed: $serverId is hidden on this device');
      return;
    }
    final notifSettings = ref.read(notificationSettingsProvider.notifier);
    final level = notifSettings.effectiveChannelLevel(serverId, channelId);

    if (level == NotificationLevel.nothing) {
      notifLog(
        'channel suppressed — notifications off for $serverId/$channelId',
      );
      return;
    }
    if (level == NotificationLevel.mentions && !isMention) return;

    final profiles = ref.read(profileProvider);
    final senderName = displayNameFor(profiles, fromPeerId);
    final serverName =
        ref.read(serverListProvider.notifier).nameOf(serverId) ?? 'Server';
    final resolvedChannelName =
        channelName ?? _channelName(serverId, channelId);
    final sourceKey = '$serverId:$channelId';
    // See notifyDm.
    text = messagePreviewText(text);

    final sink = ref.read(osNotificationSinkProvider);
    // Mobile: route by lifecycle (see notifyDm).
    if (sink.isMobile) {
      final lifecycle = ref.read(appLifecycleProvider);
      if (lifecycle.isBackground) {
        if (!_contentAllowed(mobile: true)) {
          await sink.hidden();
          return;
        }
        await sink.mobileChannel(
          serverId: serverId,
          channelId: channelId,
          serverName: serverName,
          channelName: resolvedChannelName,
          senderName: senderName,
          messageId: messageId ?? '',
          text: text,
        );
        return;
      }
      _addMessage(
        sourceKey: sourceKey,
        title: '$serverName > #$resolvedChannelName',
        avatarId: serverId,
        isDm: false,
        serverId: serverId,
        channelId: channelId,
        message: NotificationMessage(
          senderPeerId: fromPeerId,
          senderName: senderName,
          text: text,
          timestamp: DateTime.now(),
        ),
      );
      return;
    }

    if (!_contentAllowed(mobile: false)) {
      await sink.hidden();
      return;
    }
    if (await _useNativeToast()) {
      // Native OS toast: the channel line carries the sender name. Use the SENDER's
      // avatar, since passing the serverId to getPushProfile would never resolve.
      final avatar = await _avatarFor(fromPeerId);
      sink.desktopChannel(
        serverId: serverId,
        channelId: channelId,
        title: '$serverName • #$resolvedChannelName',
        body: '$senderName: $text',
        avatarBytes: avatar,
      );
    } else {
      _addMessage(
        sourceKey: sourceKey,
        title: '$serverName > #$resolvedChannelName',
        avatarId: serverId,
        isDm: false,
        serverId: serverId,
        channelId: channelId,
        message: NotificationMessage(
          senderPeerId: fromPeerId,
          senderName: senderName,
          text: text,
          timestamp: DateTime.now(),
        ),
      );
    }
  }

  /// [by] moved this person to a voice room while Hollow was not in front (#109). No
  /// notification level applies: it is about them, and their microphone may be open there.
  Future<void> notifyMoved({
    required String serverId,
    required String channelId,
    required String by,
  }) async {
    const text = 'moved you to this voice room';
    final sink = ref.read(osNotificationSinkProvider);
    if (!_contentAllowed(mobile: sink.isMobile)) {
      await sink.hiddenMove();
      return;
    }
    final mover = displayNameFor(ref.read(profileProvider), by);
    final serverName =
        ref.read(serverListProvider.notifier).nameOf(serverId) ?? 'Server';
    final room = ref.read(voiceChannelProvider).currentChannelName ??
        _channelName(serverId, channelId);
    if (sink.isMobile) {
      await sink.mobileChannel(
        serverId: serverId,
        channelId: channelId,
        serverName: serverName,
        channelName: room,
        senderName: mover,
        messageId: '',
        text: text,
      );
      return;
    }
    await sink.desktopChannel(
      serverId: serverId,
      channelId: channelId,
      title: '$serverName • #$room',
      body: '$mover $text',
      avatarBytes: await _avatarFor(by),
    );
  }

  /// Dismiss a specific card by source key.
  void dismissCard(String sourceKey) {
    state = state.where((c) => c.sourceKey != sourceKey).toList();
  }

  /// Dismiss the pending card for a DM the user just opened: otherwise the card
  /// lingers, replays later and occupies the card cap.
  void dismissDm(String peerId) => dismissCard(peerId);

  /// A block: the person's cards, toasts and banners leave the screen, and
  /// their lines leave any channel card. [ids] are their master and devices.
  Future<void> withdrawPerson(Set<String> ids) async {
    final cards = <NotificationCard>[];
    for (final c in state) {
      if (ids.contains(c.sourceKey)) continue;
      final kept = c.messages
          .where((m) => !ids.contains(m.senderPeerId))
          .toList();
      if (kept.isEmpty && c.messages.isNotEmpty) continue;
      cards.add(kept.length == c.messages.length ? c : c.withMessages(kept));
    }
    state = cards;
    await ref.read(osNotificationSinkProvider).withdrawPerson(ids);
  }

  /// Dismiss the pending card for a channel the user just opened.
  void dismissChannel(String serverId, String channelId) =>
      dismissCard('$serverId:$channelId');

  /// A channel this device hides now: its card, toast and banner leave.
  Future<void> withdrawChannel(String serverId, String channelId) async {
    dismissChannel(serverId, channelId);
    await ref
        .read(osNotificationSinkProvider)
        .withdrawChannel(serverId, channelId);
  }

  /// Dismiss all cards.
  void dismissAll() {
    state = [];
  }

  /// In-app cards are the ONE surface with no sound of its own: the native toast
  /// path rings with the OS sound, so hooking the Hollow sound here keeps
  /// one-surface-one-sound-per-message (#55).
  void _addMessage({
    required String sourceKey,
    required String title,
    required String avatarId,
    required bool isDm,
    String? serverId,
    String? channelId,
    String? peerId,
    required NotificationMessage message,
  }) {
    SoundService.instance.play(HollowSound.notification);
    final cards = List<NotificationCard>.from(state);
    final existingIndex = cards.indexWhere((c) => c.sourceKey == sourceKey);

    if (existingIndex >= 0) {
      cards[existingIndex] = cards[existingIndex].withMessage(message);
    } else {
      // At capacity: evict the OLDEST card, never silently drop the newest —
      // stale cards must not starve fresh notifications.
      if (cards.length >= 3) cards.removeAt(0);
      cards.add(
        NotificationCard(
          sourceKey: sourceKey,
          title: title,
          avatarId: avatarId,
          isDm: isDm,
          serverId: serverId,
          channelId: channelId,
          peerId: peerId,
          messages: [message],
        ),
      );
    }
    state = cards;
  }

  /// Bring the desktop window to the foreground (used when a native toast is
  /// tapped). Public so the toast open-handler in the shell can call it.
  Future<void> bringWindowToFront() => _bringWindowToFront();

  /// The inline Reply on a desktop toast. A reply never leaves a locked app,
  /// whichever toast it was typed into.
  void replyFromToast(String peerId, String text) {
    if (ref.read(appLockedProvider)) {
      notifLog('toast reply refused: the app is locked');
      return;
    }
    ref.read(chatProvider.notifier).sendMessage(peerId, text);
  }

  bool _contentAllowed({required bool mobile}) =>
      notificationContentAllowed(ref.read, mobile: mobile);

  String _channelName(String serverId, String channelId) {
    final channels = ref.read(channelListProvider);
    return channels[channelId]?.name ?? 'channel';
  }

  /// Which surface this message gets. `event_provider` already guaranteed we are
  /// NOT viewing this exact chat, so exactly ONE surface fires: a native OS toast
  /// when the window is hidden or unfocused, an in-app card only when it is
  /// visible AND provably focused.
  ///
  /// Ties go to the toast: the card is invisible whenever the window isn't on top,
  /// so guessing "focused" loses the message, guessing "unfocused" costs a toast.
  Future<bool> _useNativeToast() async {
    if (await _isWindowHidden()) return true;
    if (!await _isWindowFocused()) return true;
    notifLog('window visible + focused — routing to the in-app card');
    return false;
  }

  Future<bool> _isWindowHidden() async {
    try {
      // On Linux Wayland, isVisible() returns true even when minimized to tray.
      // Use the app-level state provider as the source of truth.
      if (Platform.isLinux) {
        return !ref.read(windowVisibleProvider);
      }
      return !(await windowManager.isVisible());
    } catch (_) {
      return false;
    }
  }

  /// Whether the user is *positively established* to be looking at our window.
  ///
  /// Two independent sources must agree: `windowFocusedProvider` (event-driven,
  /// the same source the event gate uses) and `windowManager.isFocused()` (a live
  /// foreground-window compare).
  ///
  /// The downstream branches are NOT symmetric: a native toast is always visible,
  /// an in-app card is invisible the moment another app is on top. So "focused"
  /// must be proven: either source saying "not focused" wins, and a query that
  /// throws counts as not focused.
  Future<bool> _isWindowFocused() async {
    final eventFocused = ref.read(windowFocusedProvider);
    bool nativeFocused;
    try {
      nativeFocused = await windowManager.isFocused();
    } catch (e) {
      notifLog('isFocused() threw ($e) — treating as unfocused');
      nativeFocused = false;
    }
    if (nativeFocused != eventFocused) {
      // Whichever source is wrong, the next field report names it.
      notifLog(
        'focus sources disagree: native=$nativeFocused event=$eventFocused',
      );
      // One-way repair. A missed `onWindowBlur` leaves the provider stuck on `true`,
      // and the gate in event_provider then drops the message silently; writing the
      // live native `false` back un-sticks it. Never the other direction: a wrong
      // `true` from `isFocused()` is the failure this method exists to survive.
      if (!nativeFocused) {
        ref.read(windowFocusedProvider.notifier).state = false;
      }
    }
    return nativeFocused && eventFocused;
  }

  Future<void> _bringWindowToFront() async {
    try {
      await windowManager.show();
      await windowManager.focus();
    } catch (_) {}
  }
}

final systemNotificationProvider =
    NotifierProvider<SystemNotificationNotifier, List<NotificationCard>>(
      SystemNotificationNotifier.new,
    );

/// Whether an OS surface (a notification, the OS call UI) may name a person or
/// a room or quote a message (C-35, HOL-SEC-155). Never while the lock cover is
/// up, and on a phone never with App Lock on: what it shows sits on the lock
/// screen and in the shade before any unlock. A protection state not known yet
/// counts as on.
bool notificationContentAllowed(ProviderRead read, {required bool mobile}) {
  if (read(appLockedProvider)) return false;
  if (!mobile) return true;
  final status = read(identityProtectionProvider).valueOrNull;
  return status != null && !status.hasPassword;
}
