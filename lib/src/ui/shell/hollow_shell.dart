import 'dart:async';
import 'dart:io';
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/hidden_channels_provider.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/core/services/engine_gone_hang_up.dart';
import 'package:hollow/src/core/services/android_version.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/services/destroy_flow.dart';
import 'package:hollow/src/core/services/stored_picks.dart';
import 'package:hollow/src/core/services/overlay_publisher.dart';
import 'package:hollow/src/core/providers/overlay_settings_provider.dart';
import 'package:hollow/src/core/app_relaunch.dart'
    show beforeAppExit, relaunchApp;
import 'package:hollow/src/core/earlier_engine.dart';
import 'package:hollow/src/core/providers/corner_shape_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart'
    show hangUpBeforeExit;
import 'package:hollow/src/ui/dialogs/relay_denied_dialog.dart';
import 'package:hollow/src/ui/settings/stream_overlay/overlay_port_toast.dart';
import 'package:hollow/src/core/services/app_lock_service.dart';
import 'package:hollow/src/core/services/channel_topic_service.dart';
import 'package:hollow/src/core/services/deep_link_service.dart';
import 'package:hollow/src/core/services/ios_data_dir_migration.dart';
import 'package:hollow/src/core/services/ios_push_heartbeat.dart';
import 'package:hollow/src/core/services/privacy_screen.dart';
import 'package:hollow/src/core/services/push_hints_cache.dart';
import 'package:hollow/src/core/services/relay_triggers.dart';
import 'package:hollow/src/ui/settings/longer_pin_prompt.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/models/node_status.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/window_chrome_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_navigation.dart';
import 'package:hollow/src/core/providers/home_setup_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/composer_focus_provider.dart';
import 'package:hollow/src/core/providers/composer_insert_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/help_panel_provider.dart';
import 'package:hollow/src/core/providers/hotkey_provider.dart';
import 'package:hollow/src/core/providers/member_panel_provider.dart';
import 'package:hollow/src/core/providers/device_link_sync_provider.dart';
import 'package:hollow/src/core/providers/node_provider.dart';
import 'package:hollow/src/core/services/unified_push_service.dart';
import 'package:hollow/src/core/providers/pending_join_provider.dart';
import 'package:hollow/src/core/providers/peers_provider.dart';
import 'package:hollow/src/core/providers/favourite_friends_provider.dart';
import 'package:hollow/src/core/providers/hidden_archive_dm_provider.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/security_alerts_provider.dart';
import 'package:hollow/src/core/providers/verified_peers_provider.dart';
import 'package:hollow/src/core/providers/status_provider.dart';
import 'package:hollow/src/core/providers/annotation_mode_provider.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/duress_provider.dart';
import 'package:hollow/src/rust/api/recovery.dart' as recovery_api;
import 'package:hollow/src/ui/shell/data_recovery.dart';
import 'package:hollow/src/ui/shell/first_run_link.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:hollow/src/core/providers/recent_files_sweep.dart';
import 'package:hollow/src/core/providers/channel_on_screen_provider.dart';
import 'package:hollow/src/core/providers/recording_provider.dart';
import 'package:hollow/src/core/providers/camera_blur_provider.dart';
import 'package:hollow/src/core/providers/phone_away_provider.dart';
import 'package:hollow/src/ui/call/call_actions.dart' show showNoCameraToast;
import 'package:hollow/src/ui/call/camera_blur_control.dart';
import 'package:hollow/src/core/providers/selected_peer_provider.dart';
import 'package:hollow/src/core/providers/accent_color_provider.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/core/providers/background_provider.dart';
import 'package:hollow/src/core/providers/theme_provider.dart';
import 'package:hollow/src/core/reduce_motion.dart';
import 'package:hollow/src/core/providers/local_nickname_provider.dart';
import 'package:hollow/src/core/providers/server_avatar_anim_provider.dart';
import 'package:hollow/src/core/providers/server_avatar_provider.dart';
import 'package:hollow/src/core/providers/server_banner_provider.dart';
import 'package:hollow/src/core/providers/device_proof_provider.dart';
import 'package:hollow/src/core/services/phrase_restore.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/providers/notices_choice_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/providers/updater_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/animations/ambient_background.dart';
import 'package:hollow/src/core/services/desktop_notification_service.dart';
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/chat/chat_pane.dart';
import 'package:hollow/src/ui/chat/held_out_server.dart';
import 'package:hollow/src/ui/chat/voice_channel_pane.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/components/notification_overlay.dart';
import 'package:hollow/src/ui/call/call_recording_toasts.dart';
import 'package:hollow/src/ui/dialogs/incoming_call_dialog.dart';
import 'package:hollow/src/ui/dialogs/create_channel_dialog.dart';
import 'package:hollow/src/ui/dialogs/device_link_dialog.dart';
import 'package:hollow/src/ui/dialogs/keychain_protection_dialogs.dart';
import 'package:hollow/src/ui/dialogs/mnemonic_dialog.dart';
import 'package:hollow/src/ui/dialogs/protection_prompt.dart';
import 'package:hollow/src/ui/dialogs/welcome_dialog.dart';
import 'package:hollow/src/ui/dialogs/terms_agreement_dialog.dart';
import 'package:hollow/src/core/services/terms_agreement.dart';
import 'package:hollow/src/ui/dialogs/license_key_dialog.dart';
import 'package:hollow/src/core/providers/license_key_provider.dart';
import 'package:hollow/src/core/providers/gif_library_provider.dart';
import 'package:hollow/src/core/providers/gif_provider.dart';
import 'package:hollow/src/core/providers/link_preview_settings_provider.dart';
import 'package:hollow/src/core/providers/relay_domain_provider.dart';
import 'package:hollow/src/core/providers/relay_status_provider.dart';
import 'package:hollow/src/ui/chat/hollow_link_utils.dart';
import 'package:hollow/src/core/providers/app_shortcuts_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/services/hotkeys/hotkey_binding.dart';
import 'package:hollow/src/core/services/window_fullscreen.dart';
import 'package:hollow/src/rust/api/identity.dart' as identity_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/ui/server_settings/server_settings_place.dart';
import 'package:hollow/src/ui/settings/settings_place.dart';
import 'package:hollow/src/core/providers/display_scale_provider.dart';
import 'package:hollow/src/core/providers/layout_provider.dart';
import 'package:hollow/src/core/providers/split_view_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/twitch.dart' as twitch_api;
import 'package:hollow/src/ui/guides/help_panel.dart';
import 'package:hollow/src/ui/shell/identity_unlock_dialogs.dart';
import 'package:hollow/src/ui/shell/key_missing_dialog.dart';
import 'package:hollow/src/ui/shell/bottom_bar.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/shell/friends_bar.dart';
import 'package:hollow/src/ui/shell/lock_cover.dart';
import 'package:hollow/src/ui/shell/clock_skew_banner.dart';
import 'package:hollow/src/ui/shell/system_status_banner.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/archive_provider.dart';
import 'package:hollow/src/core/providers/conference_provider.dart';
import 'package:hollow/src/core/providers/shop_tab_provider.dart';
import 'package:hollow/src/core/providers/saved_messages_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart';
import 'package:hollow/src/ui/shell/archive_dashboard.dart';
import 'package:hollow/src/ui/shell/conference_dashboard.dart';
import 'package:hollow/src/ui/shop/shop_dashboard.dart';
import 'package:hollow/src/ui/shell/home_dashboard.dart';
import 'package:hollow/src/core/providers/layout_prefs_provider.dart';
import 'package:hollow/src/ui/components/panel_resize_handle.dart';
import 'package:hollow/src/ui/shell/member_panel.dart';
import 'package:hollow/src/ui/shell/mobile_nav.dart';
import 'package:hollow/src/ui/mobile/mobile_shell.dart';
import 'package:hollow/src/core/providers/roster_provider.dart';
import 'package:hollow/src/rust/api/roster.dart' as roster_api;
import 'package:hollow/src/ui/dialogs/restore_chooser.dart';
import 'package:hollow/src/ui/shell/restore_pick_banner.dart';
import 'package:hollow/src/ui/shell/roster_lock.dart';
import 'package:hollow/src/ui/shell/server_strip.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:window_manager/window_manager.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/wallpaper_backdrop.dart';

const _kDesktopBreakpoint = 1024.0;
const _kDefaultProfileNoteKey = 'default_profile_note_shown';
const _kTabletBreakpoint = 600.0;

/// Main application shell.
///
/// Desktop is ServerStrip | ChannelSidebar | ChatPane | MemberPanel, tablet
/// drops to a toggleable member panel, mobile to one tab view plus a nav bar.
/// The app's home: the shell over the user's wallpaper. The backdrop sits
/// ABOVE the shell because the shell reads its theme in its own build; below
/// it, the panes would paint the opaque canvas over the picture (#144).
class HollowHome extends StatelessWidget {
  const HollowHome({super.key});

  @override
  Widget build(BuildContext context) =>
      const WallpaperBackdrop(child: HollowShell());
}

class HollowShell extends ConsumerStatefulWidget {
  const HollowShell({super.key});

  @override
  ConsumerState<HollowShell> createState() => _HollowShellState();
}

class _HollowShellState extends ConsumerState<HollowShell>
    with TickerProviderStateMixin, WidgetsBindingObserver {
  bool _initialized = false;

  /// iOS only: the extension's "app on screen" mark, in the App Group
  /// container, the PARENT of the data dir.
  late final IosPushHeartbeat? _pushHeartbeat = Platform.isIOS
      ? IosPushHeartbeat(
          touch: () => IosDataDirMigration.touchHeartbeat(
              Directory(hollowDataDir).parent.path),
          clear: () => IosDataDirMigration.clearHeartbeat(
              Directory(hollowDataDir).parent.path),
        )
      : null;

  // True while the identity unlocks and the DB loads. Argon2id is deliberately
  // slow (~1.5-3s on a phone, that is the at-rest protection), so the shell
  // shows a spinner rather than looking frozen. Only set under App Lock.
  bool _unlocking = false;

  // False until an identity is on disk: a fresh install meets Welcome on a bare
  // canvas, with no shell greeting nobody or failing to read a database that
  // does not exist yet.
  bool _shellOpen = false;

  // While the shell is not open: true while launch work runs (a pending link
  // import, a restore, the identity load), false while Welcome or the
  // first-run link holds the screen, so no spinner waits behind them.
  bool _preparing = true;

  // Desktop app lock. The timer polls rather than watching input, so a mouse
  // move costs a field write and nothing else.
  Timer? _idleTimer;
  bool _lockFlowRunning = false;
  // The identity opened without a prompt, so the app lock is the launch prompt.
  bool _silentStart = false;
  DateTime? _pausedAt;

  // The desktop shell fades in once at startup; nothing inside it moves.
  late final AnimationController _shellFade;
  late final CurvedAnimation _shellFadeCurve;

  // The member panel auto-collapses below the desktop breakpoint, which a high
  // interface scale can cross on its own. `_memberPanelWasOpen` holds what the
  // user had before, so widening never forces open a panel they closed.
  bool? _wideEnoughForMembers;
  bool _memberPanelWasOpen = true;

  /// Collapses or restores the member panel as the shell crosses the
  /// breakpoint. Only ON A CROSSING, so it never fights the header toggle.
  void _syncMemberPanelToWidth(bool wideEnough) {
    if (_wideEnoughForMembers == wideEnough) return;
    _wideEnoughForMembers = wideEnough;
    // Provider writes never happen during build.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      if (!wideEnough) {
        _memberPanelWasOpen = ref.read(memberPanelProvider);
        if (_memberPanelWasOpen) {
          ref.read(memberPanelProvider.notifier).state = false;
        }
      } else if (_memberPanelWasOpen && !ref.read(memberPanelProvider)) {
        ref.read(memberPanelProvider.notifier).state = true;
      }
    });
  }

  /// Tells the node a channel was opened, so it pulls that channel's relay ring
  /// if this connection has not (unread channels of the server come along).
  /// Every channel's posts arrive live either way. Idempotent.
  void _subscribeActiveChannel(String serverId, String channelId) {
    final unread = ref.read(unreadProvider);
    final prefix = '$serverId:';
    final unreadChannels = unread.channelUnreadCounts.entries
        .where((e) => e.key.startsWith(prefix) && e.value > 0)
        .map((e) => e.key.substring(prefix.length))
        .toList();
    final topics = <String>{channelId, ...unreadChannels}.toList();
    // Never throws and retries if the node is not running yet, which startup
    // auto-select can race.
    subscribeChannelTopics(serverId: serverId, channelIds: topics);
  }

  /// Wires the desktop OS-toast callbacks once at startup; the handlers reuse
  /// the same navigation the in-app notification card uses.
  void _registerDesktopNotificationHandlers() {
    if (!DesktopNotificationService.isSupported) return;

    DesktopNotificationService.registerOpenHandler((payload) async {
      // A toast can be tapped while we are in the background or the tray.
      await ref.read(systemNotificationProvider.notifier).bringWindowToFront();
      if (!mounted || payload == DesktopNotificationService.lockedPayload) {
        return;
      }
      // A toast from before the lock opens its conversation only once the
      // cover lifts.
      await _untilUnlocked();
      if (!mounted) return;
      if (payload.startsWith('channel:')) {
        final rest = payload.substring('channel:'.length);
        final sep = rest.indexOf(':');
        if (sep <= 0 || sep >= rest.length - 1) return;
        await _openChannelFromNotification(
            rest.substring(0, sep), rest.substring(sep + 1));
      } else {
        _openDmFromNotification(payload);
      }
    });

    DesktopNotificationService.registerReplyHandler((peerId, text) {
      // Inline Reply sends straight away, with no window focus needed.
      ref
          .read(systemNotificationProvider.notifier)
          .replyFromToast(peerId, text);
    });
  }

  void _openDmFromNotification(String peerId) {
    setShellTab(ref.read, null);
    ref.read(selectedPeerProvider.notifier).state = peerId;
    ref.read(selectedServerProvider.notifier).state = null;
    ref.read(channelListProvider.notifier).clear();
    ref.read(selectedChannelProvider.notifier).state = null;
    ref.read(serverSettingsOpenProvider.notifier).state = false;
    ref.read(unreadProvider.notifier).markDmSeen(peerId, null);
  }

  Future<void> _openChannelFromNotification(
      String serverId, String channelId) async {
    if (!mounted) return;
    await openServerChannel(
        ProviderScope.containerOf(context, listen: false), serverId, channelId);
  }

  @override
  void initState() {
    super.initState();

    _shellFade = AnimationController(
      vsync: this,
      value: HollowDurations.animationsDisabled ? 1.0 : 0.0,
    );
    _shellFadeCurve =
        CurvedAnimation(parent: _shellFade, curve: HollowCurves.enter);

    HardwareKeyboard.instance.addHandler(_handleGlobalKey);

    if (Platform.isAndroid || Platform.isIOS) {
      WidgetsBinding.instance.addObserver(this);
    }
    // Foreground, focus, network and wake probe the relay from here on.
    ref.read(relayTriggersProvider);

    // After the first frame, so the window is visible before anything moves.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (HollowDurations.animationsDisabled) {
        _shellFade.value = 1.0;
      } else {
        _shellFade.animateTo(1.0, duration: HollowDurations.normal);
      }
    });
    _bootstrap();
    _listenForLicenseErrors();
    listenForRelayLoginDenial(ref, () => context);
    _listenForNicknameChanges();
    _listenForRecordingEvents();
    ref.listenManual(cameraBlurNewsProvider, (_, news) {
      if (news != null && mounted) showCameraBlurNews(context, news);
    });
    ref.listenManual(cameraStayedOffProvider, (_, _) {
      if (mounted) showNoCameraToast(context);
    });
  }

  void _listenForNicknameChanges() {
    ref.listenManual(localNicknameProvider, (_, next) {
      setLocalNicknamesRef(next);
    });
  }

  void _listenForRecordingEvents() {
    ref.listenManual<RecordingState>(recordingProvider, (prev, next) {
      if (!mounted) return;
      final profiles = ref.read(profileProvider);
      final prevSet = prev?.remoteRecorders ?? const <String>{};
      final added = next.remoteRecorders.difference(prevSet);
      final removed = prevSet.difference(next.remoteRecorders);
      for (final peerId in added) {
        final name = displayNameForPeer(profiles[peerId], peerId);
        HollowToast.show(
          context,
          '$name started recording the call',
          type: HollowToastType.info,
          duration: const Duration(seconds: 4),
        );
      }
      for (final peerId in removed) {
        final name = displayNameForPeer(profiles[peerId], peerId);
        HollowToast.show(
          context,
          '$name stopped recording',
          type: HollowToastType.info,
        );
      }
    });
  }

  void _listenForLicenseErrors() {
    ref.listenManual(licenseErrorProvider, (prev, next) {
      if (next != null && mounted) {
        _handleLicenseError(next);
      }
    });
  }

  Future<void> _handleLicenseError(String reason) async {
    // The node keeps retrying a busy key on its own; the key stays stored.
    if (reason == 'license_key_in_use') {
      ref.read(licenseErrorProvider.notifier).state = null;
      if (!mounted) return;
      HollowToast.show(
        context,
        kAccessKeyFullToast,
        type: HollowToastType.info,
        duration: const Duration(seconds: 6),
      );
      return;
    }
    // The stored key stays: a relay's refusal is no reason to lose it, and only
    // the user replaces it below.
    ref.read(nodeProvider.notifier).stop();
    ref.read(licenseErrorProvider.notifier).state = null;
    final prompt = Completer<void>();
    _keyPrompt = prompt.future;
    try {
      await _askForNewKey(reason);
    } finally {
      prompt.complete();
    }
  }

  /// True while this launch links the device: its key prompts point at the key
  /// the other device already uses.
  bool _linkingThisDevice = false;

  /// The relay's key prompt while it is open; the first-run link dialog waits
  /// for it, or would cover it.
  Future<void>? _keyPrompt;

  Future<void> _askForNewKey(String reason) async {
    final friendlyMessage = switch (reason) {
      'invalid_license_key' =>
        "The relay didn't accept that access key. Check it and try again.",
      'license_key_required' => 'Enter an access key to connect.',
      _ => "The relay turned down this access key. Enter it again, or ask "
          'whoever runs the relay.',
    };

    if (!mounted) return;
    final newKey = await showLicenseKeyDialog(context,
        error: friendlyMessage, linking: _linkingThisDevice);
    if (!mounted) return;
    if (newKey != null) {
      await ref.read(licenseKeyProvider.notifier).setKey(newKey);
      await network_api.setLicenseKey(key: newKey);
      await ref.read(nodeProvider.notifier).start();
    }
  }

  /// The shell's own spinner sits UNDER the lock cover, so the flag is mirrored
  /// into a provider the cover reads.
  void _setUnlocking(bool value) {
    if (!mounted) return;
    setState(() => _unlocking = value);
    ref.read(appUnlockBusyProvider.notifier).state = value;
  }

  /// Desktop app lock, armed once the store is open. The node keeps running:
  /// only the UI is covered, and the same prompt a launch uses lifts it.
  void _armAppLock() {
    // Kept warm so a lock decision never waits on the FFI. The app switcher
    // cover and the push hints follow whether App Lock is on.
    ref.listenManual<AsyncValue<identity_api.ProtectionStatus>>(
        identityProtectionProvider, (prev, next) {
      final on = next.valueOrNull?.hasPassword;
      if (on == null) return;
      PrivacyScreen.setAppLockOn(on);
      final was = prev?.valueOrNull?.hasPassword;
      if (was != null && was != on) PushHintsCache.rewriteLast();
    }, fireImmediately: true);
    ref.listenManual(windowFocusedProvider, (_, focused) {
      if (focused) IdleClock.stamp();
    });
    ref.listenManual(appLockedProvider, (prev, locked) {
      if (locked && prev != true) _runLockFlow();
    });
    // The node keeps a pushed channel file's bytes only for a channel on screen.
    ref.listenManual<Set<ScreenChannel>>(channelsOnScreenProvider,
        (_, channels) => pushChannelsOnScreen(channels),
        fireImmediately: true);
    _idleTimer = Timer.periodic(
        const Duration(seconds: 30), (_) => _maybeAutoLock());
  }

  /// A silent start with a password set means the app lock IS the launch
  /// prompt: the node is up, so a duress code typed here signs the wide scopes.
  Future<void> _lockAtLaunchIfNeeded() async {
    if (!_silentStart) return;
    try {
      final status = await ref.read(identityProtectionProvider.future);
      if (!status.hasPassword || !mounted) return;
      ref.read(appLockedProvider.notifier).setLocked(true);
    } catch (e) {
      debugPrint('[HOLLOW] lock at launch skipped: $e');
    }
  }

  void _lockAfterBackground() {
    final pausedAt = _pausedAt;
    _pausedAt = null;
    if (pausedAt == null) return;
    if (DateTime.now().difference(pausedAt) < kRelockAfterBackground) return;
    final hasPassword =
        ref.read(identityProtectionProvider).valueOrNull?.hasPassword ?? false;
    if (!hasPassword || ref.read(appLockedProvider)) return;
    if (ref.read(appLockBusyProvider) != null) return;
    ref.read(appLockedProvider.notifier).setLocked(true);
  }

  void _maybeAutoLock() {
    if (!mounted) return;
    final hasPassword =
        ref.read(identityProtectionProvider).valueOrNull?.hasPassword ?? false;
    if (!hasPassword) return;
    if (!shouldAutoLock(
      lockAfterMinutes: ref.read(lockAfterMinutesProvider),
      lastInput: IdleClock.last,
      now: DateTime.now(),
      busy: ref.read(appLockBusyProvider) != null,
      locked: ref.read(appLockedProvider),
    )) {
      return;
    }
    ref.read(appLockedProvider.notifier).setLocked(true);
  }

  /// Covers the window, then re-prompts until the password opens it again. The
  /// prompt is the launch one, so a duress code typed here runs with the keys
  /// in memory and its wider scopes reach the other devices.
  Future<void> _runLockFlow() async {
    if (_lockFlowRunning) return;
    _lockFlowRunning = true;
    final nav = hollowNavigatorKey.currentState;
    final route = lockCoverRoute();
    nav?.push(route);
    if (DesktopNotificationService.isSupported) {
      unawaited(DesktopNotificationService.instance.withdrawAll());
    }
    try {
      while (mounted && ref.read(appLockedProvider)) {
        if (await _showPasswordUnlockDialog()) break;
        // A dismissed prompt must not spin the loop.
        await Future<void>.delayed(const Duration(milliseconds: 150));
      }
    } finally {
      if (route.isActive) nav?.removeRoute(route);
      IdleClock.stamp();
      // The prompt arms the shell's "Unlocking" overlay and only the launch
      // path clears it; an app-lock unlock has to clear it here.
      _setUnlocking(false);
      if (mounted) ref.read(appLockedProvider.notifier).setLocked(false);
      _lockFlowRunning = false;
      _maybeOfferLongerPin();
    }
  }

  /// A PIN shorter than [kMinPinDigits] typed at the last unlock. It still
  /// opens the identity; the person is asked once to choose a longer one.
  ({String secret, bool isPin})? _shortPinTyped;

  void _noteUnlockSecret(String secret, bool isPin) {
    if (isShortPin(secret)) _shortPinTyped = (secret: secret, isPin: isPin);
  }

  void _maybeOfferLongerPin() {
    final typed = _shortPinTyped;
    if (typed == null) return;
    _shortPinTyped = null;
    unawaited(_offerLongerPin(typed.secret, isPin: typed.isPin));
  }

  Future<void> _offerLongerPin(String pin, {required bool isPin}) async {
    await _untilUnlocked();
    if (!mounted || ref.read(rosterGateProvider).kind != RosterGateKind.none) {
      return;
    }
    final appLock = AppLockService();
    if (await appLock.longerPinAsked() || !mounted) return;
    await appLock.markLongerPinAsked();
    if (!mounted) return;
    await offerLongerPin(context, current: pin, isPin: isPin);
  }

  Route<void>? _rosterLock;
  bool _pendingDeviceDialogOpen = false;

  /// Keeps the roster lock in step with the gate (design ID-1), and asks about
  /// each device restored from a backup that wants to join.
  void _armRosterGate() {
    ref.listenManual<RosterGate>(rosterGateProvider, (_, _) => _syncRosterLock(),
        fireImmediately: true);
    ref.listenManual<bool>(appLockedProvider, (_, _) => _syncRosterLock());
    ref.listenManual<List<String>>(pendingDeviceAsksProvider, (_, asks) {
      if (asks.isNotEmpty) _askAboutPendingDevices();
    });
    ref.listenManual<AsyncValue<roster_api.RosterStatus>>(rosterStatusProvider, (_, next) {
      if (next.hasValue && ref.read(pendingDeviceAsksProvider).isNotEmpty) _askAboutPendingDevices();
    });
    ref.listenManual<RestoreChooserAsk?>(restoreChooserAskProvider, (_, ask) {
      if (ask != null) unawaited(_restoreOffers.afterRecovery(fresh: ask.fresh));
    });
  }

  /// The start's offers, which an after-recovery chooser waits behind.
  Future<void> _startOffers = Future<void>.value();

  late final _restoreOffers = RestoreChooserOffers(
    ProviderScope.containerOf(context, listen: false),
    alive: () => mounted,
    show: ({required fresh}) => showRestoreChooser(context, fresh: fresh),
    startChain: () => _startOffers,
  );

  /// Nothing routes above the app lock's cover, so the roster lock goes up only
  /// once the cover has lifted.
  void _syncRosterLock() {
    if (!mounted) return;
    final gate = ref.read(rosterGateProvider);
    final nav = hollowNavigatorKey.currentState;
    final route = _rosterLock;
    if (gate.kind != RosterGateKind.none && route == null) {
      if (ref.read(appLockedProvider)) return;
      final lock = rosterLockRoute();
      _rosterLock = lock;
      nav?.push(lock);
    } else if (gate.kind == RosterGateKind.none && route != null) {
      _rosterLock = null;
      if (route.isActive) nav?.removeRoute(route);
    }
  }

  /// Completes once the app lock is off.
  Future<void> _untilUnlocked() async {
    if (!ref.read(appLockedProvider)) return;
    final unlocked = Completer<void>();
    final sub = ref.listenManual<bool>(appLockedProvider, (_, locked) {
      if (!locked && !unlocked.isCompleted) unlocked.complete();
    });
    await unlocked.future;
    sub.close();
  }

  Future<void> _askAboutPendingDevices() async {
    if (_pendingDeviceDialogOpen) return;
    _pendingDeviceDialogOpen = true;
    try {
      while (mounted) {
        await _untilUnlocked();
        if (!mounted) break;
        final asks = ref.read(pendingDeviceAsksProvider);
        // Only a device that belongs can answer for another.
        if (asks.isEmpty || ref.read(rosterGateProvider).kind != RosterGateKind.none) break;
        // An unreadable roster leaves the ask queued until the roster is read again.
        if (!await showPendingDeviceDialog(context, ref, asks.first)) break;
      }
    } finally {
      _pendingDeviceDialogOpen = false;
    }
  }

  /// An identity from before 0.12 still holds the phrase it stored (already its
  /// root): shown once, checked, erased. "Later" leaves a Home reminder.
  Future<void> _offerPhraseUpgrade() async {
    // The stored phrase is on screen in this dialog: never under a locked app.
    await _untilUnlocked();
    if (!mounted || ref.read(rosterGateProvider).kind != RosterGateKind.none) return;
    String? stored;
    try {
      stored = await roster_api.storedPhraseForUpgrade();
    } catch (e) {
      debugPrint('[HOLLOW] Stored phrase check skipped: $e');
      return;
    }
    if (stored == null || !mounted) return;
    await showPhraseUpgradeDialog(context, stored);
  }

  /// The start's own offers, one after another so their dialogs never stack.
  Future<void> _offerAfterStart({required bool setUpThisLaunch}) async {
    // Read before the offers below, which wait for the roster to let this device in.
    final counted = ref.read(rosterGateProvider).kind == RosterGateKind.none;
    final done = Completer<void>();
    _startOffers = done.future;
    try {
      // First: the offers below concern the identity this copy runs on, and the
      // person may want the other one.
      await _noteDefaultProfileLeftBehind();
      await _tellStoredPicksDropped();
      await _askTermsAgreement();
      await _offerPhraseUpgrade();
      await _offerProtection();
      if (!setUpThisLaunch) await _offerKeychainLock();
      await _finishKeychainRekey();
      await _restoreOffers.atStart(countedAtStart: counted);
    } finally {
      done.complete();
    }
  }

  /// #155: this copy runs on the folder beside the app while the person's earlier
  /// identity sits in the Default profile. Said once per profile, never above the
  /// app lock's cover.
  Future<void> _noteDefaultProfileLeftBehind() async {
    await _untilUnlocked();
    final defaultRoot = defaultProfileLeftBehind();
    if (!mounted || defaultRoot == null) return;
    final shown = await storage_api
        .loadSetting(key: _kDefaultProfileNoteKey)
        .catchError((_) => null);
    if (shown != null || !mounted) return;
    await storage_api
        .saveSetting(key: _kDefaultProfileNoteKey, value: '1')
        .catchError((_) {});
    if (!mounted) return;
    network_api
        .logFromDart(message: '[PORTABLE] the Default profile holds another identity; told the person once')
        .catchError((_) {});
    await showHollowDialog<void>(
      context: context,
      builder: (_) => DefaultProfileNoteDialog(defaultRoot: defaultRoot),
    );
  }

  /// An identity made before Welcome asked for the Terms agrees once, never
  /// above the app lock's cover or a roster lock.
  Future<void> _askTermsAgreement() async {
    await _untilUnlocked();
    if (!mounted || ref.read(rosterGateProvider).kind != RosterGateKind.none) {
      return;
    }
    if (!await termsAgreementDue() || !mounted) return;
    await showTermsAgreementDialog(context);
  }

  /// A linked or restored device starts without a lock (C-IDENTITY-15). Offered
  /// once it belongs and the app lock's cover is down: never above either lock.
  Future<void> _offerProtection() async {
    if (ref.read(rosterGateProvider).kind != RosterGateKind.none) {
      final member = Completer<void>();
      final sub = ref.listenManual<RosterGate>(rosterGateProvider, (_, gate) {
        if (gate.kind == RosterGateKind.none && !member.isCompleted) {
          member.complete();
        }
      });
      await member.future;
      sub.close();
    }
    await _untilUnlocked();
    if (!mounted || ref.read(rosterGateProvider).kind != RosterGateKind.none) return;
    await offerProtectionIfDue(context);
  }

  /// The one-time offer to lock an identity from before 0.12.1 to this
  /// computer's keychain (`claimKeychainOffer` decides), never above the app
  /// lock's cover or a roster lock.
  Future<void> _offerKeychainLock() async {
    await _untilUnlocked();
    if (!mounted || ref.read(rosterGateProvider).kind != RosterGateKind.none) {
      return;
    }
    if (!await claimKeychainOffer() || !mounted) return;
    if (!await showKeychainOfferDialog(context) || !mounted) return;
    ref.invalidate(identityProtectionProvider);
    HollowToast.show(context, 'Your identity is now locked to this computer.',
        type: HollowToastType.success);
  }

  /// macOS: the one ask that moves a cached password key off the login keychain
  /// item an older build left (HOL-SEC-187), never above the app lock's cover
  /// or a roster lock.
  Future<void> _finishKeychainRekey() async {
    await _untilUnlocked();
    if (!mounted || ref.read(rosterGateProvider).kind != RosterGateKind.none) {
      return;
    }
    if (!await askToFinishKeychainRekey(context) || !mounted) return;
    HollowToast.show(context, 'Your key is secured on this Mac.',
        type: HollowToastType.success);
  }

  /// Unlocks the identity, showing a blocking dialog when one is needed.
  /// Returns false when the user cancelled.
  Future<bool> _unlockIdentity() async {
    try {
      // Without a password first: DPAPI, Keychain or plaintext.
      await identity_api.unlockIdentity();
      _silentStart = true;
      return true;
    } catch (e) {
      // The files are untouched, so the screen offers Try again first.
      if (isKeychainKeyMissing(e)) {
        if (!mounted) return false;
        return showKeyMissingScreen(context);
      }
      final msg = e.toString();
      if (msg.contains('password') || msg.contains('Password')) {
        // The keystore-held secret starts Hollow on its own; the app lock
        // then asks for the password with the keys already in memory.
        final appLock = AppLockService();
        final stored = await appLock.readLaunchSecret();
        if (stored != null) {
          try {
            // Not typed: never paced, never counted (a relaunch must not reset
            // the count of missed tries).
            await identity_api.unlockIdentityWithStoredSecret(
                secret: stored, personPresent: false);
            appLock.sessionSecret = stored;
            _silentStart = true;
            return true;
          } catch (e) {
            if (isHardwareKeyMissing(e)) return _showHardwareKeyMissingDialog();
            if (isHardwareKeyBusy(e)) {
              final opened = await _whileHardwareBusy(
                () => identity_api.unlockIdentityWithStoredSecret(
                    secret: stored, personPresent: false),
                isPin: await appLock.getLockType() == 'pin',
              );
              if (opened == true) {
                appLock.sessionSecret = stored;
                _silentStart = true;
              }
              if (opened != null) return opened;
            } else if (isWrongSecret(e)) {
              // Changed through recovery: the stored copy is stale.
              await appLock.clearLaunchSecret();
            }
          }
        }
        return _showPasswordUnlockDialog();
      }
      // A DPAPI or Keychain failure means a different machine.
      if (msg.contains('credentials') || msg.contains('device') || msg.contains('keychain')) {
        return _showDeviceBoundRecoveryDialog();
      }
      // Anything else (a corrupted file) falls back to recovery.
      if (mounted) {
        return _showDeviceBoundRecoveryDialog(unreadable: true);
      }
      return false;
    }
  }

  /// Full-screen blocking dialog for an identity copied to another machine, or
  /// one whose file would not open ([unreadable]). The 24-word phrase is the
  /// only way out.
  Future<bool> _showDeviceBoundRecoveryDialog({bool unreadable = false}) async {
    final result = await showHollowDialog<bool>(
      context: context,
      barrierDismissible: false,
      builder: (_) => RecoveryPhraseDialog(
        title: 'Identity locked',
        paragraphs: [
          unreadable
              ? "Hollow couldn't open your identity file on this device."
              : "This identity is tied to another device, so it can't open "
                  'here.',
          'Enter your 24-word recovery phrase to use it on this device.',
        ],
        confirmLabel: 'Recover identity',
        cancellable: false,
        leadingActions: [
          Builder(
            builder: (context) => HollowButton.ghost(
              onPressed: () => showDiagnosticsDialog(context,
                  starting: false,
                  trouble: unreadable ? 'identity file' : 'identity elsewhere'),
              child: const Text('Copy diagnostics'),
            ),
          ),
        ],
        onRecover: (phrase) async {
          await identity_api.restoreIdentityFromMnemonic(phrase: phrase);
          await identity_api.unlockIdentity();
          // Reset to plaintext, so the App Lock marker and biometric secret
          // are stale.
          await AppLockService().clearAll();
        },
      ),
    );
    return result == true;
  }

  /// The PIN is tied to this phone's secure hardware and that key is gone (a
  /// reset keystore, a restored phone). Nothing was deleted; only the recovery
  /// phrase opens the identity now.
  Future<bool> _showHardwareKeyMissingDialog() async {
    _setUnlocking(false);
    final result = await showHollowDialog<bool>(
      context: context,
      barrierDismissible: false,
      builder: (_) => RecoveryPhraseDialog(
        title: 'Identity locked',
        paragraphs: const [
          "Your app lock is tied to this phone's security chip, and the chip no "
              'longer holds its key. Nothing has been deleted.',
          'Enter your 24-word recovery phrase to get back into your identity. '
              'This turns off your app lock, and you can set a new one in '
              'Settings.',
        ],
        confirmLabel: 'Recover identity',
        cancellable: false,
        onRecover: (phrase) async {
          await identity_api.restoreIdentityFromMnemonic(phrase: phrase);
          await identity_api.unlockIdentity();
          await AppLockService().clearAll();
        },
      ),
    );
    return result == true;
  }

  /// The phone's secure hardware did not answer: Try again first, the recovery
  /// phrase as the way out. True once open, false when it ended without an
  /// identity, null when a retry failed some other way and the caller's own
  /// prompt takes over.
  Future<bool?> _whileHardwareBusy(Future<void> Function() retry,
      {required bool isPin}) async {
    _setUnlocking(false);
    while (true) {
      if (!mounted) return false;
      final choice = await showHollowDialog<Object>(
        context: context,
        barrierDismissible: false,
        builder: (_) =>
            HardwareKeyBusyDialog(retry: () => withTypedSecret(retry)),
      );
      if (choice == true) return true;
      if (!mounted) return false;
      if (choice == KeyMissingChoice.phrase) {
        if (await _recoverWithMnemonic(isPin: isPin)) {
          await AppLockService().clearAll();
          return true;
        }
        continue;
      }
      if (choice != null && isHardwareKeyMissing(choice)) {
        return _showHardwareKeyMissingDialog();
      }
      return null;
    }
  }

  Future<bool> _showPasswordUnlockDialog() async {
    final appLock = AppLockService();
    final lockType = await appLock.getLockType();
    final isPin = lockType == 'pin';
    final hasBiometric = await appLock.isBiometricEnabled();
    var hardwareMissing = false;
    String? hardwareBusySecret;

    /// One biometric round: OS prompt → stored secret → Rust unlock.
    Future<bool> tryBiometric() async {
      final secret = await appLock.authenticateAndGetSecret();
      if (secret == null) return false;
      // The slow Argon2id derivation runs next and the OS sheet has dismissed,
      // so the spinner belongs here.
      _setUnlocking(true);
      try {
        // A person just passed the biometric, so this clears missed tries.
        await identity_api.unlockIdentityWithStoredSecret(
            secret: secret, personPresent: true);
        appLock.sessionSecret = secret;
        _noteUnlockSecret(secret, isPin);
        return true;
      } catch (e) {
        _setUnlocking(false);
        if (isHardwareKeyMissing(e)) {
          hardwareMissing = true;
          return false;
        }
        if (isHardwareKeyBusy(e)) {
          hardwareBusySecret = secret;
          return false;
        }
        // A stale stored secret (changed via recovery) would leave the user in
        // a failing biometric loop.
        if (isWrongSecret(e)) await appLock.disableBiometric();
        return false;
      }
    }

    /// The biometric passed but the hardware did not answer: the same stored
    /// secret is tried again from the busy screen.
    Future<bool?> biometricBusy() async {
      final secret = hardwareBusySecret!;
      hardwareBusySecret = null;
      final opened = await _whileHardwareBusy(
        () => identity_api.unlockIdentityWithStoredSecret(
            secret: secret, personPresent: true),
        isPin: isPin,
      );
      if (opened == true) {
        appLock.sessionSecret = secret;
        _noteUnlockSecret(secret, isPin);
      }
      return opened;
    }

    // Most unlocks end right here.
    if (hasBiometric && await tryBiometric()) return true;
    if (!mounted) return false;
    if (hardwareMissing) return _showHardwareKeyMissingDialog();
    if (hardwareBusySecret != null) {
      final opened = await biometricBusy();
      if (opened != null) return opened;
    }

    var wrong = false;
    String? problem;
    while (true) {
      // Statement-level, not just the loop condition, so the gap after the
      // previous iteration's awaits is covered.
      if (!mounted) return false;
      final result = await showHollowDialog<String>(
        context: context,
        barrierDismissible: false,
        builder: (_) => UnlockDialog(
          isPin: isPin,
          hasBiometric: hasBiometric,
          wrong: wrong,
          waitSeconds: _appLockWait(),
          problem: problem,
        ),
      );

      if (result == null || !mounted) return false;

      if (result == kUnlockRecover) {
        final recovered = await _recoverWithMnemonic(isPin: isPin);
        if (recovered) {
          // Reset to plaintext, so the lock state is stale.
          await AppLockService().clearAll();
          return true;
        }
        wrong = false;
        problem = null;
        continue;
      }

      if (result == kUnlockBiometric) {
        if (await tryBiometric()) return true;
        if (hardwareMissing) return _showHardwareKeyMissingDialog();
        if (hardwareBusySecret != null) {
          final opened = await biometricBusy();
          if (opened != null) return opened;
        }
        continue;
      }

      // Argon2id runs next, so the spinner covers it.
      _setUnlocking(true);
      try {
        await identity_api.unlockIdentity(password: result);
        appLock.sessionSecret = result;
        _noteUnlockSecret(result, isPin);
        return true;
      } catch (e) {
        if (isDuressResult(e)) {
          // A duress code was typed and Rust has already wiped. The spinner
          // stays and nothing is said: the next thing this person sees is
          // Welcome, never a hint that the code did anything.
          await endSessionAfterDuress();
        }
        _setUnlocking(false);
        if (isHardwareKeyMissing(e)) return _showHardwareKeyMissingDialog();
        if (isHardwareKeyBusy(e)) {
          final opened = await _whileHardwareBusy(
            () => identity_api.unlockIdentity(password: result),
            isPin: isPin,
          );
          if (opened == true) {
            appLock.sessionSecret = result;
            _noteUnlockSecret(result, isPin);
          }
          if (opened != null) return opened;
          wrong = false;
          problem = null;
          continue;
        }
        // Only a wrong secret says so; a wait shows itself and no try was made.
        wrong = isWrongSecret(e);
        problem = wrong || appLockWaitFrom(e) != null
            ? null
            : friendlyError(e, fallback: "Hollow couldn't check that. Try again.");
        continue;
      }
    }
  }

  /// Seconds before the next typed try, as Rust counts them; 0 when unknown.
  int _appLockWait() {
    try {
      return identity_api.appLockWaitSecs();
    } catch (_) {
      return 0;
    }
  }

  Future<bool> _recoverWithMnemonic({required bool isPin}) async {
    final lock = isPin ? 'PIN' : 'password';
    final result = await showHollowDialog<bool>(
      context: context,
      barrierDismissible: false,
      builder: (_) => RecoveryPhraseDialog(
        title: 'Recover identity',
        paragraphs: [
          'Enter your 24-word recovery phrase to get back into this identity.',
          'This turns off your app $lock. You can set a new one in Settings.',
        ],
        confirmLabel: 'Recover',
        onRecover: (phrase) async {
          await identity_api.restoreIdentityFromMnemonic(phrase: phrase);
          await identity_api.unlockIdentity();
        },
      ),
    );
    return result == true;
  }

  /// Replays the invite a relay switch parked, now that the node is up on the
  /// new relay. Consumed exactly once: cleared BEFORE it is acted on, so a
  /// failure cannot make it reappear at every launch.
  Future<void> _resumeInviteAfterRelaySwitch() async {
    String? parked;
    try {
      parked = await storage_api.loadSetting(key: kPendingInviteAfterSwitchKey);
      if (parked == null || parked.isEmpty) return;
      await storage_api.saveSetting(
          key: kPendingInviteAfterSwitchKey, value: '');
    } catch (_) {
      return;
    }
    final link = classifyHollowLink(parked);
    // The user switched back before it could run: dropping it beats joining a
    // relay they have left.
    if (link?.relay != normalizeRelayHost(ref.read(relayDomainProvider))) return;
    DeepLinkService.instance.handleUrl(parked);
  }

  Future<void> _finishPendingWipe() => finishBootWipe();

  void _setPreparing(bool value) {
    if (_preparing == value || !mounted) return;
    setState(() => _preparing = value);
  }

  /// Builds the shell from here on; after Welcome it fades in as at launch.
  void _openShell() {
    if (_shellOpen || !mounted) return;
    setState(() => _shellOpen = true);
    if (!_shellFade.isCompleted) return;
    if (HollowDurations.animationsDisabled ||
        ReduceMotionController.instance.isReduced) {
      return;
    }
    _shellFade.value = 0;
    _shellFade.animateTo(1.0, duration: HollowDurations.normal);
  }

  Future<void> _bootstrap() async {
    if (_initialized) return;
    _initialized = true;
    final lifecycle = WidgetsBinding.instance.lifecycleState;
    if (lifecycle != null) _pushHeartbeat?.onLifecycle(lifecycle);

    // Before every boot gate: an earlier Android engine's node and store are
    // still open in this process, and the gates spare an open identity.
    final earlier = await settleEarlierEngine();
    if (earlier == EarlierEngine.endProcess) await relaunchApp();
    if (earlier == EarlierEngine.forwarded || !mounted) return;

    // Every way the app ends itself hangs up first (#146). Here rather than in
    // main(), so the fleet probe, which never runs main(), does it too.
    final container = ProviderScope.containerOf(context, listen: false);
    beforeAppExit = () => hangUpBeforeExit(container.read);
    // The exit no Dart runs: Android's activity destroyed with a call up.
    if (Platform.isAndroid) mirrorHangUpTarget(container);

    // Backing out of "Link a device" leaves a throwaway identity, and a wipe the
    // last session could not finish leaves its marker. Wipe the data dir HERE,
    // before the node starts and before the pending link import: with SQLCipher
    // handles open, Windows keeps messages.db and the next identity loads
    // forever.
    await _finishPendingWipe();
    // A relink a restart cut short is finished or undone, and an identity the
    // person set aside moves out, before the link import and anything else
    // reads the identity.
    try {
      await recovery_api.settleRelink();
    } catch (_) {}
    // macOS: keys an older build left in the login keychain move into the
    // data-protection keychain here, before any unlock or prompt (HOL-SEC-187).
    try {
      await identity_api.settleKeychainMove();
    } catch (_) {}

    // A link transfer stashed an encrypted .hollow blob. Import it FIRST, in the
    // same pre-node-start window a manual restore uses, then fall through as a
    // normal restored launch.
    var linkedThisLaunch = false;
    try {
      if (await storage_api.hasPendingLink()) {
        await storage_api.importPendingLink();
        // Only a link that landed: a failed one leaves the old identity in place.
        linkedThisLaunch = true;
      }
    } catch (e) {
      // Release builds print nothing, so the reason goes to hollow_debug.log.
      unawaited(network_api
          .logFromDart(message: '[HOLLOW-LINK] Pending link import failed: $e')
          .catchError((_) {}));
      // A dropped link takes its throwaway with it: back to Welcome.
      await _finishPendingWipe();
    }

    final bool hasExisting;
    try {
      hasExisting = await storage_api.hasIdentity();
    } catch (_) {
      // Unknown is not "none": no Welcome, and the shell shows what it can.
      _openShell();
      rethrow;
    }
    // An existing identity's shell opens once its picks are settled below:
    // until then nothing on screen reads the settings or the archive list.
    if (!hasExisting) await clearTracesOfAGoneIdentity();

    WelcomeResult? welcomeResult;
    if (!hasExisting && mounted) {
      final relinked = await keptOldDataForWelcome();
      final setAside = await readSetAsideNote().catchError((_) => null);
      if (!mounted) return;
      _setPreparing(false);
      welcomeResult = await showWelcomeDialog(context,
          relinkedTo: relinked?.profile,
          relinkedFolder: relinked?.folder,
          afterSetAside: setAside != null,
          relayDomain: setAside?.relayDomain);
      if (!mounted) return;
      _setPreparing(true);
      unawaited(recovery_api.clearRelinkWelcome().catchError((_) {}));
      if (setAside != null) {
        unawaited(recovery_api.clearSetAsideWelcome().catchError((_) {}));
      }

      // 'restored_phrase' and 'restored_backup' leave an identity on disk;
      // 'create_new' and null fall through to a normal load, which generates.
    }

    if (hasExisting && mounted) {
      // No spinner waits behind an unlock prompt; the unlock's own shows.
      _setPreparing(false);
      final unlocked = await _unlockIdentity();
      if (!unlocked || !mounted) {
        _openShell();
        return;
      }
      _setPreparing(true);
    } else {
      // A file something held at launch kept the wipe from finishing; it may be
      // free by now, and the identity about to be made must not wait for a
      // relaunch.
      await _finishPendingWipe();
      // New or just restored: no password to ask for.
      try {
        await identity_api.unlockIdentity();
      } catch (_) {
        // First launch: load() creates the identity.
      }
    }

    await ref.read(identityProvider.notifier).load();
    // The moment it exists: a launch before the link lands starts at Welcome
    // again (#123).
    if (welcomeResult?.action == 'link_device') {
      await storage_api.markLinkThrowaway().catchError((_) {});
    }
    await loadCornerShapes(ref);
    await _settleStoredPicks();
    // The throwaway is never the person's: every way out of the first-run
    // link relaunches, so no shell is built for it. A load that failed shows
    // the repair screen, and the repair opens the shell once it settled.
    if (welcomeResult?.action == 'link_device') {
      _setPreparing(false);
    } else if (ref.read(identityProvider).error == null) {
      _openShell();
    }

    if (ref.read(identityProvider).error != null) {
      if (_unlocking && mounted) setState(() => _unlocking = false);
      return;
    }
    final followUps = phraseRestoreFollowUps(welcomeResult);
    if (followUps.phraseSaved) {
      // Before Home reads its flags in _afterIdentity.
      await storage_api
          .saveSetting(key: kRecoveryPhraseSavedKey, value: '1')
          .catchError((_) {});
    }
    if (followUps.offerLock) {
      await _offerLockAfterPhraseRestore();
    }
    await _afterIdentity(
        welcomeResult: welcomeResult, linkedThisLaunch: linkedThisLaunch);
  }

  /// A phrase restore lands its keys unlocked unless the keychain default took
  /// them, so the first start offers a lock (C-IDENTITY-15), as after a link.
  Future<void> _offerLockAfterPhraseRestore() async {
    try {
      if ((await identity_api.getIdentityProtectionStatus()).isEncrypted) return;
      await storage_api.saveSetting(key: kProtectionOfferDueKey, value: '1');
    } catch (e) {
      debugPrint('[HOLLOW] Lock offer after restore skipped: $e');
    }
  }

  /// A repair put a database that opens in place of one that did not: load
  /// again and start as any launch would, on the relay the person picked.
  Future<void> _afterRepair(String relay) async {
    await ref.read(identityProvider.notifier).load();
    if (ref.read(identityProvider).error != null || !mounted) return;
    await loadCornerShapes(ref);
    await _settleStoredPicks();
    _openShell();
    if (relay != kDefaultRelayDomain) {
      await ref.read(relayDomainProvider.notifier).setDomain(relay);
      await ref.read(savedRelayListProvider.notifier).addRelay(relay);
    }
    if (mounted) {
      HollowToast.show(context,
          'This device is repaired. Your data comes back as your other devices connect.',
          type: HollowToastType.success);
    }
    await _afterIdentity(welcomeResult: null, linkedThisLaunch: false);
  }

  /// With the database open and before the shell opens on it: the ringtone and
  /// imported archives an earlier version stored by the picker's path are
  /// kept, and kept picks no setting names go.
  Future<void> _settleStoredPicks() async {
    if (ref.read(identityProvider).error != null) return;
    if (await settleStoredPicks().catchError((_) => false)) {
      ref.invalidate(ringtonePathProvider);
      ref.invalidate(importedArchivePathsProvider);
    }
    _storedPicksNotice ??= takeStoredPicksNotice();
  }

  /// What the launch could not keep of the picks an earlier version stored,
  /// told once the app is unlocked.
  String? _storedPicksNotice;

  Future<void> _tellStoredPicksDropped() async {
    final notice = _storedPicksNotice;
    if (notice == null) return;
    _storedPicksNotice = null;
    await _untilUnlocked();
    if (!mounted) return;
    HollowToast.show(context, notice,
        type: HollowToastType.error, duration: const Duration(seconds: 10));
  }

  /// Everything a launch does once the identity and its database are open.
  Future<void> _afterIdentity({
    required WelcomeResult? welcomeResult,
    required bool linkedThisLaunch,
  }) async {
    if (welcomeResult?.action != 'link_device') {
      await _startUp(
          welcomeResult: welcomeResult, linkedThisLaunch: linkedThisLaunch);
      return;
    }
    _linkingThisDevice = true;
    await runFirstRunLink(
      context,
      startUp: () =>
          _startUp(welcomeResult: welcomeResult, linkedThisLaunch: false),
      keyPrompt: () => _keyPrompt,
    );
  }

  /// The launch up to a running node; false when it stopped short of one.
  Future<bool> _startUp({
    required WelcomeResult? welcomeResult,
    required bool linkedThisLaunch,
  }) async {
    final identity = ref.read(identityProvider);
    // Agreed on Welcome before the database existed; a failed save only means
    // the one-time question comes back.
    if (welcomeResult?.agreedTerms == true) {
      await recordTermsAgreement().catchError((_) {});
    }

    // Must follow the identity load, which opens the DB. Building the provider
    // self-applies the persisted mode to ReduceMotionController, refining the OS
    // flag main() seeded.
    try {
      await ref.read(reduceMotionProvider.future);
      if (ReduceMotionController.instance.isReduced) {
        if (!_shellFade.isCompleted) _shellFade.value = 1.0;
      }
    } catch (_) {}

    // 'link_device' creates a THROWAWAY identity that the snapshot pull
    // replaces, so there is no mnemonic worth backing up.
    final isLinkDevice = welcomeResult?.action == 'link_device';

    // Node startup and relay connect take a few seconds, and without this the
    // welcome dialog just vanishes until the link prompt appears.
    if (isLinkDevice && mounted) {
      showConnectingDialog(context, message: 'Connecting to link your device…');
    }

    // Shown once and never stored: the dialog asks for a few words back.
    if (identity.mnemonic != null && mounted && !isLinkDevice) {
      showMnemonicDialog(context, identity.mnemonic!);
    }

    await ref.read(relayDomainProvider.notifier).loadCached();
    await ref.read(savedRelayListProvider.notifier).loadCached();
    if (welcomeResult != null && welcomeResult.relayDomain != kDefaultRelayDomain) {
      await ref.read(relayDomainProvider.notifier).setDomain(welcomeResult.relayDomain);
      await ref.read(savedRelayListProvider.notifier).addRelay(welcomeResult.relayDomain);
    }
    final relayDomain = ref.read(relayDomainProvider);
    // The status feed announces the OFFICIAL relay, and its eager fetch can
    // beat the domain we just loaded.
    ref.read(statusProvider.notifier).onRelayLoaded();
    await network_api.setRelayUrl(domain: relayDomain);
    await ref.read(licenseKeyProvider.notifier).loadCached();

    // Pushed explicitly, like the relay URL: the Rust-side gate defaults
    // permissive until this lands (issue #41).
    await ref.read(autoDownloadOnProvider.notifier).pushToNode();

    // GIF source settings, pushed explicitly for the same reason: proxy
    // override, the user's own key, its allowlist and the content rating.
    await ref.read(gifProxyUrlProvider.notifier).loadCached();
    await ref.read(gifApiKeyProvider.notifier).loadCached();
    await ref.read(gifMediaHostsProvider.notifier).loadCached();
    await ref.read(gifRatingProvider.notifier).loadCached();
    await ref.read(gifAutoplayProvider.notifier).loadCached();
    // Link previews (issue #45), pushed here rather than read lazily so the
    // first URL typed already honours them.
    await ref.read(linkPreviewsEnabledProvider.notifier).loadCached();
    await ref.read(showLinkPreviewsProvider.notifier).loadCached();
    await ref.read(embedProxyUrlProvider.notifier).loadCached();
    // AFTER the source settings: saved GIFs store proxy-RELATIVE paths and
    // resolve against whatever source is active.
    await ref.read(gifLibraryProvider.notifier).loadCached();
    // No source coupling: a sticker's bytes are already a local
    // content-addressed blob, so there is no proxy base to resolve against.
    await ref.read(stickerRecentsProvider.notifier).loadCached();
    await ref.read(stickerLastTabProvider.notifier).loadCached();
    await ref.read(stickerPacksProvider.notifier).loadCached();
    await ref.read(stickerPackOrderProvider.notifier).loadCached();
    // Warmed late so the GIF picker opens without a spinner.
    Future.delayed(const Duration(seconds: 5), () {
      if (mounted) {
        ref.read(gifCatalogProvider).prefetchTrending(ref.read(gifRatingHereProvider));
      }
    });

    // LOCAL-FIRST RENDER: everything the conversation and server lists need is
    // a pure SQLCipher read, so it all loads before the network phase and the
    // shell shows real content instead of "connecting" behind a 5s HTTP call.

    // Before unread, which is computed from it.
    await ref.read(serverListProvider.notifier).loadFromDb();

    // Before the node starts, so sync events do not race loadAll.
    try {
      final servers = ref.read(serverListProvider);
      final serverChannels = <String, List<String>>{};
      for (final sid in servers.keys) {
        final channels = await crdt_api.getServerChannels(serverId: sid);
        serverChannels[sid] = channels.map((c) => c.channelId).toList();
      }
      final dmPeerIds = await storage_api.getDmPeerIds();
      // Before unread, which depends on the notification levels.
      await ref.read(notificationSettingsProvider.notifier)
          .loadAll(servers.keys.toList(), serverChannels, dmPeerIds);
      await ref.read(unreadProvider.notifier).loadAll(serverChannels, dmPeerIds);
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load unread state: $e');
    }

    // Before the profiles, so names never flash a colour the switch hides.
    await ref.read(showNameColorsProvider.notifier).load();
    // The DM list's source, and a pure local read, so it precedes the network.
    await ref.read(profileProvider.notifier).loadAll();
    await ref.read(friendsProvider.notifier).loadAll();

    // Pure DB reads: behind fetchRelayStatus a slow relay means seconds of the
    // wrong theme on a fully local render.
    await ref.read(themeModeProvider.notifier).load();
    await ref.read(accentHueProvider.notifier).load();
    await ref.read(customThemesProvider.notifier).load();
    // Dock vs Classic shell (#58): read from a provider's build() this races the
    // store open, and Classic never survives a restart.
    await ref.read(layoutModeProvider.notifier).load();
    await ref.read(messageDisplayProvider.notifier).load();
    await UnifiedPushController.instance.loadWorked();
    // Home's first-run checklist flags, same reason.
    await ref
        .read(homeSetupProvider.notifier)
        .load(ref.read(updaterProvider).currentDisplay);
    await ref.read(noticesChoiceProvider.notifier).load();
    // After the DB is open, and before the network phase: no status notice
    // shows until the stored stamp is read.
    await ref.read(statusProvider.notifier).loadDismissed();
    // App lock, same reason: the store has to be open first.
    await ref.read(lockAfterMinutesProvider.notifier).load();
    _armAppLock();
    await _lockAtLaunchIfNeeded();
    // A cold-start protocol launch waits in the service until the launch
    // unlock is behind us and the app lock, if any, is up to hold it.
    DeepLinkService.instance.notifyShellReady();
    // A removed device, or one restored from a backup and still waiting, locks
    // before the local lists show.
    await ref.read(rosterGateProvider.notifier).refresh();
    _armRosterGate();
    _maybeOfferLongerPin();
    // Display size (issue #20): loadSetting throws until the store is open.
    await ref.read(uiScaleProvider.notifier).load();
    await ref.read(chatTextScaleProvider.notifier).load();
    // Panel widths, panel zoom, profile-card style and the folded member-list
    // sections (issue #54): all watched by the first frame.
    await loadLayoutPrefs(ref);
    await ref.read(backgroundProvider.notifier).load();
    await ref.read(accentPresetsProvider.notifier).load();
    // UI sound pack (#55): the notifiers mirror their value into SoundService's
    // statics, because the sounds fire from notifiers with no `ref` of their own.
    await ref.read(soundEffectsEnabledProvider.notifier).load();
    await ref.read(soundEffectsVolumeProvider.notifier).load();
    // Building the provider is what publishes the volume to SoundService, so
    // without this the first outgoing call of a session rings at the default.
    try {
      await ref.read(ringtoneVolumeProvider.future);
    } catch (e) {
      debugPrint('[HOLLOW] ringtone volume preload failed: $e');
    }
    await ref.read(localNicknameProvider.notifier).loadAll();
    setLocalNicknamesRef(ref.read(localNicknameProvider));
    await ref.read(serverStripLayoutProvider.notifier).loadLayout();
    // Must be known BEFORE the node starts: the first TURN credentials land
    // moments after and IceConfigNotifier composes the ICE map from this flag,
    // so loading it later leaves a window with direct candidates.
    await ref.read(alwaysRelayCallsProvider.notifier).load();
    await ref.read(directWithNonFriendsProvider.notifier).load();
    // Peer media forwarding, on the same timing and pushed into the node right
    // after it starts.
    await ref.read(peerForwardingProvider.notifier).load();
    // Stream overlay layout and listening sensitivity (#97), same reason.
    await ref.read(overlayLayoutProvider.notifier).load();
    await ref.read(overlayListenSettingsProvider.notifier).load();

    // The lists are populated from the local DB, so the network phase can run
    // behind an already-visible shell.
    if (_unlocking && mounted) setState(() => _unlocking = false);

    final earlyAcceptedPeerIds = ref
        .read(friendsProvider)
        .values
        .where((f) => f.status == 'accepted')
        .map((f) => f.peerId)
        .toList();
    if (earlyAcceptedPeerIds.isNotEmpty) {
      ref.read(chatProvider.notifier).loadLastMessagePreviews(earlyAcceptedPeerIds);
    }
    // Saved messages is a DM with our own master, never a friend row, so the
    // list above misses it and Home showed no preview until it was opened. Its
    // id settles on the master only once the device list loads, hence a listen.
    ref.listenManual<String?>(savedMessagesPeerIdProvider, (_, id) {
      if (id == null) return;
      ref.read(chatProvider.notifier).loadLastMessagePreviews([id]);
    }, fireImmediately: true);

    // NETWORK PHASE, once the local UI is populated. This is the blocking 5s
    // HTTP call, and it is non-fatal: fetchRelayStatus swallows errors and
    // answers license-not-required.
    final relayStatus = await fetchRelayStatus(domain: relayDomain);
    ref.read(relayStatusProvider.notifier).set(relayStatus);
    if (relayStatus.licenseRequired) {
      var cachedKey = ref.read(licenseKeyProvider);
      if (cachedKey == null && mounted) {
        final enteredKey =
            await showLicenseKeyDialog(context, linking: isLinkDevice);
        if (!mounted) return false;
        if (enteredKey != null) {
          await ref.read(licenseKeyProvider.notifier).setKey(enteredKey);
          cachedKey = enteredKey;
        } else {
          return false;
        }
      }
      if (cachedKey != null) {
        await network_api.setLicenseKey(key: cachedKey);
      }
    }

    await ref.read(nodeProvider.notifier).start();

    // The node keeps each ask until a holder is online, so this need not wait.
    unawaited(ref
        .read(recentFilesSweepProvider)
        .runIfDue(linkedThisLaunch: linkedThisLaunch)
        .catchError((_) {}));

    // The node brings our own roster up to date at start.
    await ref.read(rosterGateProvider.notifier).refresh();
    // A launch that set this identity up (new, restored, linked) asks its own
    // questions, so the keychain offer waits for a later one.
    final setUpThisLaunch = welcomeResult != null || linkedThisLaunch;
    unawaited(_offerAfterStart(setUpThisLaunch: setUpThisLaunch));
    // Behind the start's offers: the restore chooser for the servers it owned.
    if (phraseRestoreFollowUps(welcomeResult).askChooser && mounted) {
      askForRestoreChooser(ProviderScope.containerOf(context, listen: false),
          fresh: true);
    }

    await _resumeInviteAfterRelaySwitch();

    // The node starts with forwarding OFF, so the loaded setting is mirrored in.
    ref.read(peerForwardingProvider.notifier).pushToNode();

    // The OBS overlay comes back only now, past the launch unlock; it serves
    // nothing while App Lock is up (#97).
    if (overlayServerSupported()) {
      ref.read(overlayPublisherProvider);
      await ref.read(overlayServerProvider.notifier).restore();
    }

    // Rust already loaded this at node startup; this is only for the Dart UI's
    // toggle.
    ref.read(invisibleModeProvider.notifier).load();

    // AFTER the node starts, which is what restores the in-memory entries and
    // rejoins their rooms; the strip watches this map on the first frame (#58).
    await ref.read(pendingJoinsProvider.notifier).load();

    // The relay's availability registry is RAM-only, so this re-registers on
    // every start. Retention loads FIRST, or the enable re-apply reads the wrong
    // window.
    ref.read(offlineInboxRetentionProvider.notifier).load().then((_) {
      ref.read(offlineInboxProvider.notifier).load();
    }).catchError((_) {});

    // A credential verifies for its 90-day window and the one after, so there is
    // a whole window in which to renew it silently from the persisted refresh
    // token. Fire-and-forget needs the explicit catchError
    // (`feedback_ffi_fire_and_forget_catcherror`).
    if (ref.read(twitchAvailableProvider)) {
      twitch_api.twitchMaintainOwnerCredential().then((minted) {
        if (minted) ref.read(profileProvider.notifier).loadAll();
      }).catchError((e) {
        debugPrint('[HOLLOW] Twitch re-verify skipped: $e');
      });
    }

    // One-shot: move animated avatars authored before the asset-rail split off
    // the pushed profile blob. An un-awaited FFI rejection reaches the zone
    // crash handler, and a migration that cannot run is not worth a crash.
    network_api.migrateProfileMediaOnce().then((moved) {
      if (moved) ref.read(profileProvider.notifier).loadAll();
    }).catchError((e) {
      debugPrint('[HOLLOW] Profile media migration skipped: $e');
    });

    final serverIds = ref.read(serverListProvider).keys.toList();
    ref.read(serverAvatarProvider.notifier).loadAll(serverIds);
    ref.read(serverAvatarAnimProvider.notifier).loadAll(serverIds);
    ref.read(serverBannerProvider.notifier).loadAll(serverIds);

    await ref.read(favouriteFriendsProvider.notifier).load();

    await ref.read(hiddenArchiveDmsProvider.notifier).load();

    // Master-keyed, mirroring Rust's ingest guard set, so the Block UI and
    // channel hiding are correct at boot.
    await ref.read(blockedUsersProvider.notifier).load();

    await ref.read(verifiedPeersProvider.notifier).load();

    // Loaded, not only streamed: an alert raised while the app was closed has to
    // be waiting in the conversation on the next launch, or it is missable.
    await ref.read(securityAlertsProvider.notifier).load();

    await ref.read(systemNotificationProvider.notifier).init();
    _registerDesktopNotificationHandlers();

    // Primed so the screen-share sheet can lock the audio toggle on Android < 10
    // without a first-frame flash.
    if (Platform.isAndroid) await AndroidScreenAudioSupport.prime();
    return true;
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (!(Platform.isAndroid || Platform.isIOS)) return;
    // Event routing picks an OS notification or an in-app banner from this, so
    // it is set BEFORE the _initialized guard and is always current.
    ref.read(appLifecycleProvider.notifier).state = state;
    if (!_initialized) return;
    // The relay socket follows the lifecycle in RelayTriggers: closed a few
    // seconds into the background, resumed by its foreground probe.
    // Off screen the live node lets go of the relay soon after, so the NSE
    // runs its own fetch while we are gone.
    _pushHeartbeat?.onLifecycle(state);
    if (state == AppLifecycleState.resumed) {
      _lockAfterBackground();
    } else if (state == AppLifecycleState.paused) {
      _pausedAt ??= DateTime.now();
    }
  }

  @override
  void dispose() {
    if (Platform.isAndroid || Platform.isIOS) {
      WidgetsBinding.instance.removeObserver(this);
    }
    _pushHeartbeat?.stop();
    HardwareKeyboard.instance.removeHandler(_handleGlobalKey);
    _idleTimer?.cancel();
    _shellFadeCurve.dispose();
    _shellFade.dispose();
    super.dispose();
  }

  /// Global keyboard shortcut handler, on HardwareKeyboard so it works whatever
  /// has focus. Bindings come from [appShortcutsProvider], and `matchesEvent`
  /// carries the AltGr guard: a held Alt is the user typing a layout character
  /// (AZERTY @ is AltGr+à, issue #43), never a shortcut.
  bool _handleGlobalKey(KeyEvent event) {
    IdleClock.stamp();
    if (event is! KeyDownEvent) return false;
    // Locked: the unlock prompt owns the keyboard, so every binding goes quiet
    // and the key still reaches its field.
    if (ref.read(appLockedProvider)) return false;
    // A keybind capture field is armed: the user is TYPING a binding, and acting
    // here would fire the shortcut being rebound.
    if (ref.read(keybindCaptureActiveProvider)) return false;

    final hk = HardwareKeyboard.instance;
    final binds =
        ref.read(appShortcutsProvider).valueOrNull ?? kAppShortcutDefaults;
    bool match(AppShortcut s) => binds[s]!.matchesEvent(event, hk);

    if (match(AppShortcut.openSettings)) {
      toggleSettings(ref.read);
      return true;
    }

    if (match(AppShortcut.toggleMemberPanel)) {
      final current = ref.read(memberPanelProvider);
      ref.read(memberPanelProvider.notifier).state = !current;
      return true;
    }

    if (match(AppShortcut.lockNow)) {
      requestAppLock(ref, context);
      return true;
    }

    if (match(AppShortcut.quickSearch)) {
      final current = ref.read(chatSearchOpenProvider);
      ref.read(chatSearchOpenProvider.notifier).state = !current;
      return true;
    }

    if (match(AppShortcut.toggleFullscreen) && FullscreenNotifier.supported) {
      ref.read(fullscreenProvider.notifier).toggle();
      return true;
    }

    // Interface zoom (issue #20). The DEFAULT bindings keep their aliases: "+"
    // is Shift+= on most layouts and the numpad variants count. A custom binding
    // matches exactly.
    if (_matchZoom(event, hk, binds[AppShortcut.zoomIn]!, AppShortcut.zoomIn,
        const [LogicalKeyboardKey.equal, LogicalKeyboardKey.add,
            LogicalKeyboardKey.numpadAdd],
        shiftTolerant: true)) {
      ref.read(uiScaleProvider.notifier).nudge(1);
      return true;
    }
    if (_matchZoom(event, hk, binds[AppShortcut.zoomOut]!, AppShortcut.zoomOut,
        const [LogicalKeyboardKey.minus, LogicalKeyboardKey.numpadSubtract],
        shiftTolerant: true)) {
      ref.read(uiScaleProvider.notifier).nudge(-1);
      return true;
    }
    if (_matchZoom(event, hk, binds[AppShortcut.zoomReset]!,
        AppShortcut.zoomReset,
        const [LogicalKeyboardKey.digit0, LogicalKeyboardKey.numpad0])) {
      ref.read(uiScaleProvider.notifier).reset();
      return true;
    }

    if (match(AppShortcut.toggleSplitView)) {
      if (ref.read(layoutModeProvider) == LayoutMode.dock) {
        final split = ref.read(splitViewProvider);
        if (split.isSplit) {
          ref.read(splitViewProvider.notifier).closeSplit();
        } else {
          ref.read(splitViewProvider.notifier).openSplit();
        }
        return true;
      }
    }

    if (match(AppShortcut.focusLeftPane)) {
      final split = ref.read(splitViewProvider);
      if (split.isSplit) {
        ref.read(splitViewProvider.notifier).setFocus(0);
        return true;
      }
    }

    if (match(AppShortcut.focusRightPane)) {
      final split = ref.read(splitViewProvider);
      if (split.isSplit) {
        ref.read(splitViewProvider.notifier).setFocus(1);
        return true;
      }
    }

    return false;
  }

  /// Zoom keeps its aliases while on the default binding: every key in
  /// [aliasKeys] triggers, and [shiftTolerant] ignores shift (Ctrl+Shift+= IS
  /// Ctrl++). A custom binding goes through [HotkeyBinding.matchesEvent].
  bool _matchZoom(KeyEvent event, HardwareKeyboard hk, HotkeyBinding binding,
      AppShortcut shortcut, List<LogicalKeyboardKey> aliasKeys,
      {bool shiftTolerant = false}) {
    if (binding != shortcut.defaultBinding) {
      return binding.matchesEvent(event, hk);
    }
    final isCtrl = hk.isControlPressed && !hk.isAltPressed; // AltGr guard
    if (!isCtrl) return false;
    if (!shiftTolerant && hk.isShiftPressed) return false;
    return aliasKeys.contains(event.logicalKey);
  }

  ChatMessage? _lastMessage(
      String peerId, Map<String, ChatMessage> lastMessages) {
    return lastMessages[peerId];
  }

  String _formatTime(DateTime dt) {
    final now = DateTime.now();
    if (dt.year == now.year && dt.month == now.month && dt.day == now.day) {
      return '${dt.hour.toString().padLeft(2, '0')}:${dt.minute.toString().padLeft(2, '0')}';
    }
    return '${dt.month}/${dt.day}';
  }

  Widget _buildChannelSidebar({
    required Map<String, dynamic> peers,
    required Map<String, ChatMessage> lastMessages,
    required String? selectedPeerId,
    required NodeStatus nodeStatus,
    required ServerInfo? selectedServer,
    required Map<String, ChannelInfo> channels,
    required String? selectedChannelId,
    required String channelLayoutJson,
    double? width,
    bool dockMode = false,
  }) {
    return ChannelSidebar(
      // A _ChannelSidebarSeam always follows this one and paints the divider.
      edgeBorder: false,
      peers: Map.from(peers),
      lastMessages: lastMessages,
      selectedPeerId: selectedPeerId,
      nodeStatus: nodeStatus,
      // The user's dragged width (issue #54) unless a caller overrides it.
      width: width ?? ref.watch(channelSidebarWidthProvider),
      dockMode: dockMode,
      showUserBar: !dockMode,
      onPeerSelected: (peerId) {
        setShellTab(ref.read, null);
        ref.read(selectedPeerProvider.notifier).state = peerId;
        final lastMsg = ref.read(lastDmMessageProvider)[peerId];
        ref.read(unreadProvider.notifier).markDmSeen(peerId, lastMsg?.messageId);
        ref.read(mobileTabProvider.notifier).state = MobileTab.chats;
        requestComposerFocus(ref.read, ComposerInsert.dmScope(peerId));
      },
      lastMessage: (peerId) => _lastMessage(peerId, lastMessages),
      formatTime: _formatTime,
      selectedServer: selectedServer,
      channels: channels,
      allChannels: ref.watch(channelListProvider),
      selectedChannelId: selectedChannelId,
      onChannelSelected: (channelId) {
        ref.read(selectedChannelProvider.notifier).state = channelId;
        final serverId = ref.read(selectedServerProvider);
        if (serverId != null) {
          final map = Map<String, String>.from(
              ref.read(lastChannelPerServerProvider));
          map[serverId] = channelId;
          ref.read(lastChannelPerServerProvider.notifier).state = map;
          final latestId = ref
              .read(channelChatProvider.notifier)
              .latestIdOf(serverId, channelId);
          ref.read(unreadProvider.notifier)
              .markChannelSeen(serverId, channelId, latestId);
          _subscribeActiveChannel(serverId, channelId);
          requestComposerFocus(
              ref.read, ComposerInsert.channelScope(serverId, channelId));
        }
        ref.read(mobileTabProvider.notifier).state = MobileTab.servers;
      },
      onCreateChannel: () {
        if (selectedServer != null) {
          showCreateChannelDialog(context, selectedServer.serverId);
        }
      },
      onOpenSettings: () {
        if (selectedServer == null) return;
        if (ref.read(serverSettingsOpenProvider)) {
          closeServerSettings(ref.read);
        } else {
          openServerSettings(ref.read, selectedServer.serverId);
        }
      },
      canManageChannels: selectedServer != null &&
          (ref.watch(myPermissionsProvider(selectedServer.serverId)).whenOrNull(
              data: (perms) => (perms & Permission.manageChannels) != 0) ?? false),
      channelLayoutJson: channelLayoutJson,
    );
  }

  Widget _buildChannelPlaceholder(HollowTheme hollow, ChannelInfo? channel) {
    return Column(
      children: [
        Container(
          constraints: const BoxConstraints(minHeight: 48),
          padding: const EdgeInsets.symmetric(
              horizontal: HollowSpacing.lg, vertical: HollowSpacing.sm),
          decoration: BoxDecoration(
            color: hollow.surface,
            border: Border(bottom: BorderSide(color: hollow.border)),
          ),
          child: Row(
            children: [
              Icon(LucideIcons.hash, size: 20, color: hollow.textSecondary),
              const SizedBox(width: HollowSpacing.sm),
              // Larger Text: the name yields to the trailing action and
              // ellipsizes rather than pushing it off.
              Expanded(
                child: Text(
                  channel?.name ?? 'Unknown Channel',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: HollowTypography.subheading.copyWith(
                    color: hollow.textPrimary,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
              const SizedBox(width: HollowSpacing.sm),
              HollowTooltip(
                message: 'Toggle member panel',
                child: HollowPressable(
                  semanticLabel: 'Toggle member panel',
                  onTap: () => ref
                      .read(memberPanelProvider.notifier)
                      .state = !ref.read(memberPanelProvider),
                  borderRadius: BorderRadius.circular(hollow.radiusMd),
                  padding: const EdgeInsets.all(HollowSpacing.xs),
                  child: Icon(LucideIcons.users,
                      size: 20, color: hollow.textSecondary),
                ),
              ),
            ],
          ),
        ),
        Expanded(
          child: HollowEmptyState(
            glyph: LucideIcons.hash,
            title: 'Welcome to #${channel?.name ?? "general"}',
            description: 'Channel messages coming soon.',
          ),
        ),
      ],
    );
  }

  Widget _buildChatOrEmpty({
    required HollowTheme hollow,
    required String? selectedPeerId,
    required Map<String, dynamic> peers,
    required String? selectedChannelId,
    required Map<String, ChannelInfo> channels,
  }) {
    final archiveOpen = ref.watch(archiveTabOpenProvider);
    if (archiveOpen) {
      return const ArchiveDashboard();
    }

    final conferenceOpen = ref.watch(conferenceTabOpenProvider);
    if (conferenceOpen) {
      return const ConferenceDashboard();
    }

    if (ref.watch(shopTabOpenProvider)) {
      return const ShopDashboard();
    }

    final heldOut = heldOutPaneForOpenServer(ref);
    if (heldOut != null) return heldOut;

    if (selectedChannelId != null) {
      final channel = channels[selectedChannelId];
      final serverId = ref.read(selectedServerProvider);
      if (serverId != null && channel != null) {
        // Voice channels get a dedicated pane with lounge + screen sharing.
        if (channel.channelType == ChannelType.voice) {
          return VoiceChannelPane(
            key: ValueKey(('vc', serverId, selectedChannelId)),
            serverId: serverId,
            channelId: selectedChannelId,
            channelName: channel.name,
          );
        }
        return _channelChat(serverId, channel);
      }
      return _buildChannelPlaceholder(hollow, channel);
    }
    // The Home dashboard is a DOCK surface and stays one: Classic's centre pane
    // only ever shows what the left panels select, so putting the dock's Home
    // tab there makes the two layouts bleed into each other (#58).
    if (selectedPeerId == null) {
      return ref.watch(layoutModeProvider) == LayoutMode.dock
          ? const HomeDashboard()
          : const HollowEmptyState(
              glyph: LucideIcons.messageSquare,
              title: 'Select a peer to start chatting',
            );
    }
    return _dmChat(selectedPeerId);
  }

  /// What the left pane of a split shows.
  Widget _buildLeftChatOrEmpty({
    required String? selectedPeerId,
    required String? selectedChannelId,
    required Map<String, ChannelInfo> channels,
  }) {
    final serverId = ref.read(selectedServerProvider);
    final channel = channels[selectedChannelId];
    if (serverId != null && channel != null) {
      return _channelChat(serverId, channel, splitPaneIndex: 0);
    }
    if (selectedPeerId != null) return _dmChat(selectedPeerId, splitPaneIndex: 0);
    return const HollowEmptyState(
      glyph: LucideIcons.messageSquare,
      title: 'Select a conversation',
    );
  }

  // One key per conversation, split or not, so it lives on as a split opens and
  // closes around it. The server is in it: two can hold a channel of the same id.

  Widget _channelChat(String serverId, ChannelInfo channel,
          {int? splitPaneIndex}) =>
      ChannelChatPane(
        key: ValueKey(('ch', serverId, channel.channelId)),
        serverId: serverId,
        channelId: channel.channelId,
        channelName: channel.name,
        splitPaneIndex: splitPaneIndex,
      );

  Widget _dmChat(String peerId, {int? splitPaneIndex}) => ChatPane(
        key: ValueKey(peerId),
        peerId: peerId,
        splitPaneIndex: splitPaneIndex,
      );

  /// The server settings place when open, scoped to its own server when that
  /// is not the selected one (opened from a split's right pane).
  Widget? _serverSettingsPlace(bool open) {
    if (!open) return null;
    final target = ref.watch(serverSettingsTargetProvider);
    if (target == null) return null;
    const place = ServerSettingsPlace();
    return target == ref.watch(selectedServerProvider)
        ? place
        : ForeignServerSettingsScope(serverId: target, child: place);
  }

  @override
  Widget build(BuildContext context) {
    // Desktop only: the controller self-activates in a call and idles otherwise
    // (issue #38).
    if (!Platform.isAndroid && !Platform.isIOS) {
      ref.watch(hotkeyControllerProvider);
    }
    listenOverlayPortChanged(ref, context);

    // Annotation mode hides the shell so the apps underneath show through the
    // transparent window; the drawing surface is an OverlayEntry in the root
    // Navigator and stays above this empty route.
    if (ref.watch(annotationModeProvider)) {
      return const SizedBox.shrink();
    }

    // Pops the confirm flow globally, unless a link dialog is already showing:
    // that one re-renders into the confirm view, while a second dialog would
    // re-run initState and mint a fresh code.
    ref.listen<DeviceLinkState>(deviceLinkSyncProvider, (prev, next) {
      if (next.phase == LinkPhase.confirmPush &&
          prev?.phase != LinkPhase.confirmPush &&
          !deviceLinkDialogIsOpen &&
          mounted) {
        showDeviceLinkDialog(context, mode: DeviceLinkMode.showCode);
      }
    });

    // On every change, NOT only an explicit sidebar click: a server's first
    // channel is auto-selected, and without a subscription live MLS
    // topic-broadcasts never arrive until the next sync request.
    ref.listen<String?>(selectedChannelProvider, (prev, next) {
      if (next == null || next == prev) return;
      // The selection batch writes selectedChannel BEFORE selectedServer and
      // this fires on the channel write, so reading the server now returns the
      // OLD one and subscribes the new channel under the WRONG relay room. One
      // microtask lets the batch settle.
      Future.microtask(() {
        if (!mounted) return;
        final serverId = ref.read(selectedServerProvider);
        final channelId = ref.read(selectedChannelProvider);
        if (serverId != null && channelId != null) {
          _subscribeActiveChannel(serverId, channelId);
        }
      });
    });

    // The channel being viewed can stop being visible in real time: a raised
    // tier, a demotion, its opt-in label switched off.
    ref.listen<Map<String, ChannelInfo>>(
        visibleChannelsProvider, (before, _) => _leaveHiddenChannel(before));
    // Server settings hold that back while they are open, so closing them looks
    // again. A microtask later: a server switch closes them mid-batch, with the
    // new selection beside the old channel list.
    ref.listen<bool>(serverSettingsOpenProvider, (_, open) {
      if (!open) Future.microtask(_leaveHiddenChannel);
    });

    final hollow = HollowTheme.of(context);

    // Bootstrap stops at a failed identity load, so nothing below would ever
    // fill in: say so instead of an empty shell reading "Connecting".
    final identityError = ref.watch(identityProvider
        .select((s) => s.isLoaded ? null : s.error));
    if (identityError != null) {
      return DataTroubleScreen(error: identityError, onRepaired: _afterRepair);
    }
    if (!_shellOpen) {
      final canvas = ColoredBox(
        color: hollow.background,
        child: _preparing && !_unlocking
            ? const Center(child: HollowSpinner.large(delayed: true))
            : null,
      );
      if (!_unlocking) return canvas;
      return Stack(
          fit: StackFit.expand,
          children: [canvas, _UnlockingOverlay(hollow: hollow)]);
    }

    final nodeState = ref.watch(nodeProvider);
    final peers = ref.watch(peersProvider);
    final selectedPeerId = ref.watch(selectedPeerProvider);
    final lastMessages = ref.watch(lastDmMessageProvider);

    final memberPanelOpen = ref.watch(memberPanelProvider);
    final helpPanelOpen = ref.watch(helpPanelOpenProvider);

    final servers = ref.watch(serverListProvider);
    final selectedServerId = ref.watch(selectedServerProvider);
    final channels = ref.watch(visibleChannelsProvider);
    final selectedChannelId = ref.watch(selectedChannelProvider);
    final selectedServer =
        selectedServerId != null ? servers[selectedServerId] : null;
    final channelLayout = ref.watch(channelLayoutProvider);
    final settingsOpen = ref.watch(serverSettingsOpenProvider);

    final layoutMode = ref.watch(layoutModeProvider);
    final fullscreen = ref.watch(fullscreenProvider);

    final shellBody = LayoutBuilder(
      builder: (context, constraints) {
        final width = constraints.maxWidth;
        final isDesktop = width >= _kDesktopBreakpoint;
        // Android and iOS ALWAYS get the mobile shell: a tablet or a landscape
        // phone crosses the breakpoint and would fall into the desktop layout.
        final isMobile = width < _kTabletBreakpoint ||
            Platform.isAndroid ||
            Platform.isIOS;

        if (isMobile) {
          return const MobileShell();
        }

        _syncMemberPanelToWidth(isDesktop);

        final isDesktopPlatform =
            Platform.isWindows || Platform.isLinux || Platform.isMacOS;

        Widget body;

        if (layoutMode == LayoutMode.dock) {
          body = _buildDockLayout(
            hollow: hollow,
            isDesktopPlatform: isDesktopPlatform,
            isDesktop: isDesktop,
            peers: peers,
            lastMessages: lastMessages,
            selectedPeerId: selectedPeerId,
            nodeStatus: nodeState.status,
            selectedServer: selectedServer,
            selectedServerId: selectedServerId,
            channels: channels,
            selectedChannelId: selectedChannelId,
            channelLayout: channelLayout,
            settingsOpen: settingsOpen,
            memberPanelOpen: memberPanelOpen,
            helpPanelOpen: helpPanelOpen,
          );
        } else {
          body = _buildClassicLayout(
            hollow: hollow,
            isDesktopPlatform: isDesktopPlatform,
            isDesktop: isDesktop,
            peers: peers,
            lastMessages: lastMessages,
            selectedPeerId: selectedPeerId,
            nodeStatus: nodeState.status,
            selectedServer: selectedServer,
            selectedServerId: selectedServerId,
            channels: channels,
            selectedChannelId: selectedChannelId,
            channelLayout: channelLayout,
            settingsOpen: settingsOpen,
            memberPanelOpen: memberPanelOpen,
            helpPanelOpen: helpPanelOpen,
          );
        }

        // setAsFrameless() removed the edge and corner resize handles; this
        // puts them back. Fullscreen disables every edge (no frame for them to
        // drive) but keeps the widget MOUNTED: dropping it swaps the type above
        // the whole shell, which re-inflates it, and the composer's autofocus
        // then pulls focus out of an open dialog so Escape stops reaching it.
        if (isDesktopPlatform) {
          body = DragToResizeArea(
            enableResizeEdges: fullscreen ? const <ResizeEdge>[] : null,
            child: body,
          );
        }

        // Tab order follows the visual layout without any manual ordering
        // (a11y 2.6); dialogs pushed above this trap their own focus.
        body = FocusTraversalGroup(
          policy: ReadingOrderTraversalPolicy(),
          child: body,
        );

        return FadeTransition(
          opacity: _shellFadeCurve,
          child: _ShellScaffold(body: body),
        );
      },
    );

    // Without the spinner the shell looks frozen through the Argon2id wait.
    if (!_unlocking) return shellBody;
    return Stack(
      children: [shellBody, _UnlockingOverlay(hollow: hollow)],
    );
  }

  /// Classic layout: ServerStrip | ChannelSidebar | ChatPane | MemberPanel.
  Widget _buildClassicLayout({
    required HollowTheme hollow,
    required bool isDesktopPlatform,
    required bool isDesktop,
    required Map<String, dynamic> peers,
    required Map<String, ChatMessage> lastMessages,
    required String? selectedPeerId,
    required NodeStatus nodeStatus,
    required ServerInfo? selectedServer,
    required String? selectedServerId,
    required Map<String, ChannelInfo> channels,
    required String? selectedChannelId,
    required String channelLayout,
    required bool settingsOpen,
    required bool memberPanelOpen,
    required bool helpPanelOpen,
  }) {
    // A voice room brings its own side panel (its chat), and there is only
    // ever one, so the member panel steps aside.
    final selectedChannel = selectedChannelId != null ? channels[selectedChannelId] : null;
    final voiceRoomSelected =
        selectedChannel?.channelType == ChannelType.voice;

    return Column(
      children: [
        // Full-width strip at the very top, self-hiding when there is nothing
        // to announce.
        const SystemStatusBanner(),
        const ClockSkewBanner(),
        // Dock and the phone carry this on Home, which Classic does not have.
        const RestorePickBanner(),
        Expanded(
          child: Row(
            children: [
              const RepaintBoundary(child: ServerStrip()),
              // Help is a tool over every place, Settings included.
              if (ref.watch(settingsTabOpenProvider)) ...[
                const Expanded(child: SettingsPlace()),
                HelpPanelSlider(visible: helpPanelOpen),
              ] else if (_serverSettingsPlace(settingsOpen)
                  case final place?) ...[
                Expanded(child: place),
                HelpPanelSlider(visible: helpPanelOpen),
              ] else ...[
              _buildChannelSidebar(
                peers: peers,
                lastMessages: lastMessages,
                selectedPeerId: selectedPeerId,
                nodeStatus: nodeStatus,
                selectedServer: selectedServer,
                channels: channels,
                selectedChannelId: selectedChannelId,
                channelLayoutJson: channelLayout,
              ),
              const _ChannelSidebarSeam(),
              Expanded(
                child: RepaintBoundary(
                  child: AmbientBackground(
                    color1: hollow.accent,
                    // Switching conversations is instant; the key resets the
                    // pane's state per conversation.
                    child: Container(
                      key: ValueKey(_mainPaneKey(
                          selectedServerId: selectedServerId,
                          selectedChannelId: selectedChannelId,
                          selectedPeerId: selectedPeerId)),
                      color: hollow.background,
                      child: _buildChatOrEmpty(
                        hollow: hollow,
                        selectedPeerId: selectedPeerId,
                        peers: peers,
                        selectedChannelId: selectedChannelId,
                        channels: channels,
                      ),
                    ),
                  ),
                ),
              ),
              // Docked at every width: re-opening it has to PUSH the chat
              // over, because an overlay would cover the header's own toggle.
              _MemberPanelSlot(
                visible: selectedServerId != null &&
                    memberPanelOpen &&
                    !voiceRoomSelected &&
                    !(selectedServer?.channelsWithheld ?? false),
              ),
              HelpPanelSlider(visible: helpPanelOpen),
              ],
            ],
          ),
        ),
      ],
    );
  }

  /// Identifies what the main pane shows, so its state resets on a switch. No
  /// centre tab shows in a [split].
  Object _mainPaneKey({
    required String? selectedServerId,
    required String? selectedChannelId,
    required String? selectedPeerId,
    bool split = false,
  }) {
    if (!split) {
      if (ref.watch(archiveTabOpenProvider)) return 'archive';
      if (ref.watch(conferenceTabOpenProvider)) return 'conference';
      if (ref.watch(shopTabOpenProvider)) return 'shop';
    }
    return (selectedServerId, selectedChannelId, selectedPeerId);
  }

  /// Moves off a selected channel we can no longer see, to the next visible text
  /// channel, else to the server's home. [before] is the list that still had it.
  void _leaveHiddenChannel([Map<String, ChannelInfo>? before]) {
    if (!mounted) return;
    final selectedChannel = ref.read(selectedChannelProvider);
    final serverId = ref.read(selectedServerProvider);
    if (selectedChannel == null || serverId == null) return;
    final visible = ref.read(visibleChannelsProvider);
    if (visible.containsKey(selectedChannel)) return;
    sayChannelHidden(ref.read,
        before: before?[selectedChannel],
        now: ref.read(channelListProvider)[selectedChannel]);
    // Do not yank the user out of the settings panel; it owns its own state.
    if (ref.read(serverSettingsOpenProvider)) return;
    final fallback =
        firstTextChannelInLayout(visible, ref.read(channelLayoutProvider));
    ref.read(selectedChannelProvider.notifier).state = fallback;
    if (fallback != null) {
      final map =
          Map<String, String>.from(ref.read(lastChannelPerServerProvider));
      map[serverId] = fallback;
      ref.read(lastChannelPerServerProvider.notifier).state = map;
    }
  }

  /// Dock layout: FriendsBar, then ChannelSidebar + ChatPane + MemberPanel,
  /// then BottomBar.
  Widget _buildDockLayout({
    required HollowTheme hollow,
    required bool isDesktopPlatform,
    required bool isDesktop,
    required Map<String, dynamic> peers,
    required Map<String, ChatMessage> lastMessages,
    required String? selectedPeerId,
    required NodeStatus nodeStatus,
    required ServerInfo? selectedServer,
    required String? selectedServerId,
    required Map<String, ChannelInfo> channels,
    required String? selectedChannelId,
    required String channelLayout,
    required bool settingsOpen,
    required bool memberPanelOpen,
    required bool helpPanelOpen,
  }) {
    final splitState = ref.watch(splitViewProvider);

    // A voice room brings its own side panel (its chat), and there is only
    // ever one, so the member panel steps aside.
    final selectedChannel = selectedChannelId != null ? channels[selectedChannelId] : null;
    final voiceRoomSelected =
        selectedChannel?.channelType == ChannelType.voice;

    // Closing the left pane in split mode leaves the right pane's context to be
    // applied to the global providers.
    if (splitState.pendingMigration != null) {
      WidgetsBinding.instance.addPostFrameCallback((_) async {
        final migration = ref.read(splitViewProvider).pendingMigration;
        if (migration == null) return;
        // Cleared even when the server cannot be read: kept, every rebuild would
        // try again and one day pull the person away from what they opened since.
        try {
          if (migration.serverId != null) {
            // Fetch first, then batch the writes, so there are no intermediate
            // rebuilds.
            final channels = await ChannelListNotifier.fetchChannels(
                migration.serverId!);
            final layout = await ChannelLayoutNotifier.fetchLayout(
                migration.serverId!);
            ref.read(selectedPeerProvider.notifier).state = null;
            ref
                .read(channelListProvider.notifier)
                .setChannels(channels, serverId: migration.serverId!);
            ref.read(channelLayoutProvider.notifier)
                .setLayout(layout, serverId: migration.serverId!);
            ref.read(selectedServerProvider.notifier).state =
                migration.serverId;
            ref.read(selectedChannelProvider.notifier).state =
                migration.channelId;
          } else if (migration.peerId != null) {
            ref.read(selectedPeerProvider.notifier).state =
                migration.peerId;
            ref.read(selectedServerProvider.notifier).state = null;
            ref.read(selectedChannelProvider.notifier).state = null;
          }
        } catch (e) {
          debugPrint('[HOLLOW] Split: the right pane could not move over: $e');
        } finally {
          ref.read(splitViewProvider.notifier).clearPendingMigration();
        }
      });
    }

    final effectiveServerId = splitState.isSplit && splitState.focusedPane == 1
        ? splitState.rightPane?.serverId
        : selectedServerId;

    final settingsPlace = ref.watch(settingsTabOpenProvider)
        ? const SettingsPlace()
        : _serverSettingsPlace(settingsOpen);

    return Column(
      children: [
        const _DockChromeClaim(child: RepaintBoundary(child: FriendsBar())),

        // Self-hides unless there is a banner-worthy notice, so it reaches
        // users whatever they are viewing.
        const SystemStatusBanner(),
        const ClockSkewBanner(),

        Expanded(
          child: settingsPlace != null
              // Help is a tool over every place, Settings included.
              ? Row(
                  children: [
                    Expanded(child: settingsPlace),
                    HelpPanelSlider(visible: helpPanelOpen),
                  ],
                )
              : ClipRect(child: Row(
            children: [
              if (selectedServerId != null)
                Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    _buildChannelSidebar(
                      peers: peers,
                      lastMessages: lastMessages,
                      selectedPeerId: selectedPeerId,
                      nodeStatus: nodeStatus,
                      selectedServer: selectedServer,
                      channels: channels,
                      selectedChannelId: selectedChannelId,
                      channelLayoutJson: channelLayout,
                      dockMode: true,
                    ),
                    const _ChannelSidebarSeam(),
                  ],
                ),

              // Switching conversations is instant; the keys reset the pane's
              // state per conversation while the ambient layer stays put.
              Expanded(
                child: _DockChatArea(
                  hollow: hollow,
                  main: Container(
                    key: ValueKey(_mainPaneKey(
                        selectedServerId: selectedServerId,
                        selectedChannelId: selectedChannelId,
                        selectedPeerId: selectedPeerId,
                        split: splitState.isSplit)),
                    color: hollow.background,
                    child: splitState.isSplit
                        ? _buildLeftChatOrEmpty(
                            selectedPeerId: selectedPeerId,
                            selectedChannelId: selectedChannelId,
                            channels: channels,
                          )
                        : _buildChatOrEmpty(
                            hollow: hollow,
                            selectedPeerId: selectedPeerId,
                            peers: peers,
                            selectedChannelId: selectedChannelId,
                            channels: channels,
                          ),
                  ),
                ),
              ),

              // Hidden during split view and VC screen share. Width is not
              // gated: below the breakpoint it starts collapsed and re-opening
              // pushes the chat over, keeping the header's toggle reachable.
              if (!splitState.isSplit)
                _MemberPanelSlot(
                  visible: effectiveServerId != null &&
                      memberPanelOpen &&
                      !voiceRoomSelected &&
                      !(selectedServer?.channelsWithheld ?? false),
                ),
              HelpPanelSlider(visible: helpPanelOpen),
            ],
          )),
        ),

        const RepaintBoundary(child: BottomBar()),
      ],
    );
  }

}

/// Tells the app root the dock's header carries the window chrome while it is
/// mounted, so the 32 px title bar folds away. Written after the frame and
/// cleared in a microtask, never during a build.
class _DockChromeClaim extends ConsumerStatefulWidget {
  final Widget child;
  const _DockChromeClaim({required this.child});

  @override
  ConsumerState<_DockChromeClaim> createState() => _DockChromeClaimState();
}

class _DockChromeClaimState extends ConsumerState<_DockChromeClaim> {
  late final StateController<bool> _claim =
      ref.read(dockOwnsWindowChromeProvider.notifier);

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _claim.state = true;
    });
  }

  @override
  void dispose() {
    final claim = _claim;
    Future.microtask(() => claim.state = false);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.child;
}

/// The member panel's place in the row. It shows and hides instantly: a width
/// animation would re-wrap the chat text on every frame.
class _MemberPanelSlot extends StatelessWidget {
  final bool visible;

  const _MemberPanelSlot({required this.visible});

  @override
  Widget build(BuildContext context) {
    if (!visible) return const SizedBox.shrink();
    return const _MemberPanelWithSeam();
  }
}

/// The draggable seam on the channel sidebar's right edge (issue #54).
///
/// A strip of its own rather than an overlay on the panel edge: that edge is
/// the channel list's scrollbar gutter now, and a handle sitting on it would
/// eat the thumb.
class _ChannelSidebarSeam extends ConsumerWidget {
  const _ChannelSidebarSeam();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return PanelResizeHandle(
      label: 'Resize the channel list',
      width: ref.watch(channelSidebarWidthProvider),
      onResize: (w) =>
          ref.read(channelSidebarWidthProvider.notifier).setWidth(w),
      onReset: () => ref.read(channelSidebarWidthProvider.notifier).reset(),
    );
  }
}

/// The member panel plus the seam on its LEFT edge, so dragging left widens
/// it (issue #54).
class _MemberPanelWithSeam extends ConsumerWidget {
  const _MemberPanelWithSeam();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        PanelResizeHandle(
          label: 'Resize the member list',
          panelOnRight: true,
          width: ref.watch(memberPanelWidthProvider),
          onResize: (w) =>
              ref.read(memberPanelWidthProvider.notifier).setWidth(w),
          onReset: () => ref.read(memberPanelWidthProvider.notifier).reset(),
        ),
        // The seam paints the divider on this panel's left edge.
        const RepaintBoundary(child: MemberPanel(edgeBorder: false)),
      ],
    );
  }
}

const _kSplitDividerWidth = 6.0;

/// The line over a split's panes, in the accent on the focused one.
const _kPaneFocusStrip = 2.0;

/// The right pane's channel list. The left one is the person's to size.
const _kRightListWidth = 200.0;

/// The dock's centre: [main], and in a split a draggable divider and the right
/// section beside it. [main] keeps its place in the tree either way, or its
/// conversation would start over as the split opens and closes.
class _DockChatArea extends ConsumerStatefulWidget {
  final HollowTheme hollow;
  final Widget main;

  const _DockChatArea({required this.hollow, required this.main});

  @override
  ConsumerState<_DockChatArea> createState() => _DockChatAreaState();
}

class _DockChatAreaState extends ConsumerState<_DockChatArea> {
  @override
  Widget build(BuildContext context) {
    // The left message box lives on as a split opens, but the new pane has the
    // focus: what is typed next must not land on the left.
    ref.listen(splitViewProvider.select((s) => s.isSplit), (_, split) {
      if (split) FocusManager.instance.primaryFocus?.unfocus();
    });
    final hollow = widget.hollow;
    final splitState = ref.watch(splitViewProvider);
    final isSplit = splitState.isSplit;
    final rightPane = splitState.rightPane ?? const PaneContext();
    final dividerPos = splitState.dividerPosition;
    final focusedPane = splitState.focusedPane;

    final leftFlex = (dividerPos * 1000).round();
    final rightFlex = ((1 - dividerPos) * 1000).round();
    final onScreen = ref.watch(channelsOnScreenProvider);
    final fixed = _kSplitDividerWidth +
        (rightPane.serverId == null ? 0 : _kRightListWidth);

    return LayoutBuilder(
      builder: (_, box) => Row(
        children: [
          // The left pane uses the global providers, so it stays out of the scope
          // on the right, which starts over with every channel picked there. Its
          // width is worked out because the right list is in that scope: the
          // divider shares what the fixed parts leave.
          SizedBox(
            width: isSplit
                ? math.max(0, box.maxWidth - fixed) *
                    leftFlex /
                    (leftFlex + rightFlex)
                : box.maxWidth,
            child: GestureDetector(
              onTap: isSplit
                  ? () => ref.read(splitViewProvider.notifier).setFocus(0)
                  : null,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  // A strip of its own, not a border: one that comes and goes
                  // would slide the chat by its width.
                  if (isSplit)
                    AnimatedContainer(
                      duration: HollowDurations.fast,
                      height: _kPaneFocusStrip,
                      color: focusedPane == 0
                          ? hollow.accent
                          : hollow.accent.withValues(alpha: 0),
                    ),
                  Expanded(
                    child: SplitPane(
                      index: isSplit ? 0 : null,
                      child: RepaintBoundary(
                        child: AmbientBackground(
                          color1: hollow.accent,
                          child: widget.main,
                        ),
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),

          if (isSplit) ...[
            _SplitDivider(
              onDrag: (details) {
                // Delta-based, or the divider snaps to centre.
                final renderBox = context.findRenderObject() as RenderBox;
                final totalWidth = renderBox.size.width;
                if (totalWidth > 0) {
                  final delta = details.delta.dx / totalWidth;
                  final current = ref.read(splitViewProvider).dividerPosition;
                  ref
                      .read(splitViewProvider.notifier)
                      .setDividerPosition(current + delta);
                }
              },
            ),

            // One scope for the whole right section, sidebar and chat.
            Expanded(
              child: SplitPane(
                index: 1,
                child: ProviderScope(
                  key: ValueKey('split-${rightPane.serverId}:${rightPane.channelId}:${rightPane.peerId}'),
                  overrides: [
                    selectedServerProvider
                        .overrideWith((ref) => rightPane.serverId),
                    selectedChannelProvider
                        .overrideWith((ref) => rightPane.channelId),
                    selectedPeerProvider
                        .overrideWith((ref) => rightPane.peerId),
                    // One answer for the window: read from in here it would hang on
                    // the overridden selection, which Riverpod refuses (debug builds).
                    channelsOnScreenProvider.overrideWithValue(onScreen),
                  ],
                  child: Row(
                    children: [
                      if (rightPane.serverId case final serverId?)
                        ForeignServerSettingsScope(
                            serverId: serverId, child: const _RightPaneSidebar()),
                      Flexible(
                        child: GestureDetector(
                          onTap: () =>
                              ref.read(splitViewProvider.notifier).setFocus(1),
                          child: AnimatedContainer(
                            duration: HollowDurations.fast,
                            decoration: BoxDecoration(
                              border: Border(
                                top: BorderSide(
                                  color: focusedPane == 1
                                      ? hollow.accent
                                      : hollow.accent.withValues(alpha: 0),
                                  width: _kPaneFocusStrip,
                                ),
                              ),
                            ),
                            child: RepaintBoundary(
                              child: AmbientBackground(
                                color1: hollow.accent,
                                child: _RightPaneChatContent(hollow: hollow),
                              ),
                            ),
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
          ],
        ],
      ),
    );
  }
}

/// Channel sidebar for the right pane in split view, over the channel list and
/// layout its [ForeignServerSettingsScope] holds: its menus edit those.
class _RightPaneSidebar extends ConsumerWidget {
  const _RightPaneSidebar();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final selectedServerId = ref.watch(selectedServerProvider);

    if (selectedServerId == null) return const SizedBox.shrink();

    // After the frame: this scope works its list out while it builds, when no
    // selection may move.
    ref.listen(
        visibleChannelsProvider,
        (before, _) => WidgetsBinding.instance.addPostFrameCallback((_) {
              if (context.mounted) _leaveHidden(ref, selectedServerId, before);
            }));
    final selectedChannelId = ref.watch(selectedChannelProvider);
    final servers = ref.watch(serverListProvider);
    final selectedServer = servers[selectedServerId];

    return ChannelSidebar(
      peers: const {},
      lastMessages: const {},
      selectedPeerId: null,
      nodeStatus: NodeStatus.connected,
      onPeerSelected: (_) {},
      lastMessage: (_) => null,
      formatTime: (_) => '',
      selectedServer: selectedServer,
      channels: ref.watch(visibleChannelsProvider),
      allChannels: ref.watch(channelListProvider),
      selectedChannelId: selectedChannelId,
      onChannelSelected: (channelId) {
        ref.read(splitViewProvider.notifier).setRightChannel(channelId);
      },
      onCreateChannel: () {
        if (selectedServer != null) {
          showCreateChannelDialog(context, selectedServer.serverId);
        }
      },
      onOpenSettings: () {
        if (selectedServer != null) {
          openServerSettings(ref.read, selectedServer.serverId);
        }
      },
      canManageChannels: selectedServer != null &&
          (ref
                  .watch(
                      myPermissionsProvider(selectedServer.serverId))
                  .whenOrNull(
                      data: (perms) =>
                          (perms & Permission.manageChannels) != 0) ??
              false),
      channelLayoutJson: ref.watch(channelLayoutProvider),
      width: _kRightListWidth,
      dockMode: true,
      showUserBar: false,
    );
  }

  /// The pane leaves a channel it no longer lists, as the main one does.
  void _leaveHidden(
      WidgetRef ref, String serverId, Map<String, ChannelInfo>? before) {
    final open = ref.read(splitViewProvider).rightPane;
    final channelId = open?.channelId;
    if (open?.serverId != serverId || channelId == null) return;
    // Empty because it is not read yet, which says nothing of the channel.
    if (ref.read(channelListProvider.notifier).serverId != serverId) return;
    final shown = ref.read(visibleChannelsProvider);
    if (shown.containsKey(channelId)) return;
    sayChannelHidden(ref.read,
        before: before?[channelId],
        now: ref.read(channelListProvider)[channelId]);
    ref
        .read(splitViewProvider.notifier)
        .setRightChannel(channelToOpen(shown, ref.read(channelLayoutProvider)));
  }
}

/// Chat content for the right pane in split view (no sidebar).
class _RightPaneChatContent extends ConsumerWidget {
  final HollowTheme hollow;
  const _RightPaneChatContent({required this.hollow});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final selectedChannelId = ref.watch(selectedChannelProvider);
    final selectedPeerId = ref.watch(selectedPeerProvider);
    final selectedServerId = ref.watch(selectedServerProvider);

    // The sidebar moves the pane on; until it has, nothing of a hidden channel shows.
    final hidden = selectedChannelId != null &&
        selectedServerId != null &&
        ref.watch(ageGateProvider
            .select((g) => g.hidesChannel(selectedServerId, selectedChannelId))) &&
        ref.watch(ownVoiceRoomProvider(selectedServerId)) != selectedChannelId;
    if (selectedChannelId != null && selectedServerId != null && !hidden) {
      return _RightChannelChat(
        serverId: selectedServerId,
        channelId: selectedChannelId,
      );
    }

    if (selectedPeerId != null && selectedPeerId.isNotEmpty) {
      return Container(
        color: hollow.background,
        child: ChatPane(
          key: ValueKey('dm-r:$selectedPeerId'),
          peerId: selectedPeerId,
          splitPaneIndex: 1,
        ),
      );
    }

    return Container(
      color: hollow.background,
      child: const HollowEmptyState(
        glyph: LucideIcons.columns,
        title: 'Select a conversation',
      ),
    );
  }
}

/// Loads the channel name from FFI, then renders ChannelChatPane.
class _RightChannelChat extends StatefulWidget {
  final String serverId;
  final String channelId;
  const _RightChannelChat({
    required this.serverId,
    required this.channelId,
  });

  @override
  State<_RightChannelChat> createState() => _RightChannelChatState();
}

class _RightChannelChatState extends State<_RightChannelChat> {
  final Map<String, String> _nameCache = {};

  @override
  Widget build(BuildContext context) {
    final cacheKey = '${widget.serverId}:${widget.channelId}';
    final name = _nameCache[cacheKey];

    if (name == null) {
      _loadName();
      return const SizedBox.shrink();
    }

    return ChannelChatPane(
      key: ValueKey('ch-r:${widget.channelId}'),
      serverId: widget.serverId,
      channelId: widget.channelId,
      channelName: name,
      splitPaneIndex: 1,
    );
  }

  Future<void> _loadName() async {
    final cacheKey = '${widget.serverId}:${widget.channelId}';
    if (_nameCache.containsKey(cacheKey)) return;
    try {
      final channels = await crdt_api.getServerChannels(
          serverId: widget.serverId);
      for (final ch in channels) {
        _nameCache['${widget.serverId}:${ch.channelId}'] = ch.name;
      }
    } catch (_) {
      _nameCache[cacheKey] = widget.channelId;
    }
    if (mounted) setState(() {});
  }
}

/// Draggable vertical divider between split panes.
class _SplitDivider extends StatefulWidget {
  final void Function(DragUpdateDetails) onDrag;

  const _SplitDivider({required this.onDrag});

  @override
  State<_SplitDivider> createState() => _SplitDividerState();
}

class _SplitDividerState extends State<_SplitDivider> {
  bool _hovering = false;
  bool _dragging = false;

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final isActive = _hovering || _dragging;

    return MouseRegion(
      cursor: SystemMouseCursors.resizeColumn,
      onEnter: (_) => setState(() => _hovering = true),
      onExit: (_) => setState(() => _hovering = false),
      child: GestureDetector(
        onHorizontalDragStart: (_) => setState(() => _dragging = true),
        onHorizontalDragUpdate: widget.onDrag,
        onHorizontalDragEnd: (_) => setState(() => _dragging = false),
        child: AnimatedContainer(
          duration: HollowDurations.fast,
          width: _kSplitDividerWidth,
          color: hollow.accent.withValues(alpha: isActive ? 0.3 : 0),
          child: Center(
            child: AnimatedContainer(
              duration: HollowDurations.fast,
              width: isActive ? 2 : 1,
              height: 40,
              decoration: BoxDecoration(
                color: isActive
                    ? hollow.accent
                    : hollow.border,
                borderRadius: BorderRadius.circular(hollow.radiusXs),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Full-screen overlay while the identity unlocks and the local DB loads:
/// Argon2id alone is ~1.5-3s on a phone, which reads as a frozen shell. It
/// dismisses once the conversation list is populated.
class _UnlockingOverlay extends StatelessWidget {
  final HollowTheme hollow;
  const _UnlockingOverlay({required this.hollow});

  @override
  Widget build(BuildContext context) {
    return Positioned.fill(
      // Outside every route, so it sets its own text style.
      child: DefaultTextStyle(
        style: HollowTypography.body,
        child: Container(
          color: hollow.background.withValues(alpha: 0.82),
          alignment: Alignment.center,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(LucideIcons.lockKeyholeOpen, size: 32, color: hollow.accent),
              const SizedBox(height: HollowSpacing.lg),
              const HollowSpinner.medium(),
              const SizedBox(height: HollowSpacing.lg),
              Text(
                'Unlocking…',
                style: HollowTypography.body
                    .copyWith(color: hollow.textPrimary),
              ),
              const SizedBox(height: HollowSpacing.xs),
              Text(
                'Decrypting your messages',
                style: HollowTypography.caption
                    .copyWith(color: hollow.textSecondary),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// The shell's scaffold. Over a wallpaper the canvas is clear: the picture
/// and its dim are painted by [HollowHome]'s backdrop.
class _ShellScaffold extends StatelessWidget {
  final Widget body;
  const _ShellScaffold({required this.body});

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      backgroundColor: HollowTheme.of(context).background,
      body: Stack(
        children: [
          body,
          const NotificationOverlay(),
          const CallRecordingToasts(),
          const IncomingCallOverlay(),
        ],
      ),
    );
  }
}

/// What a launch owes a Welcome phrase restore: a lock offer after either
/// branch, on a recovery the chooser for the servers it owned
/// (PHRASE_RESTORE_DESIGN 1.1 step 4), and the phrase counted as saved, since
/// the person just typed it and Rust checked it.
@visibleForTesting
({bool offerLock, bool askChooser, bool phraseSaved}) phraseRestoreFollowUps(
    WelcomeResult? result) {
  if (result?.action != 'restored_phrase') {
    return (offerLock: false, askChooser: false, phraseSaved: false);
  }
  return (
    offerLock: true,
    askChooser: result!.branch == PhraseRestoreBranch.recover,
    phraseSaved: true,
  );
}
