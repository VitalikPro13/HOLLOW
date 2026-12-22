import 'dart:async';
import 'dart:io';

import 'package:app_links/app_links.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/ui/dialogs/age_gate_dialogs.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/conference_provider.dart';
import 'package:hollow/src/core/providers/room_provider.dart';
import 'package:hollow/src/core/providers/pending_join_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/app.dart';
import 'package:hollow/src/ui/chat/hollow_link_utils.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/dialogs/recovery_pool_dialog.dart';
import 'package:hollow/src/ui/dialogs/relay_switch_dialog.dart';
import 'package:hollow/src/ui/mobile/mobile_conferences_route.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/ui/shop/redeem_code_dialog.dart';
import 'package:hollow/src/ui/shell/voice_room_switch.dart' show confirmMeetingLinkJoin;

/// The OS link as Hollow parses it. The dev flavor registers `hollow-dev://`
/// so it never steals links from an installed release; its links read as
/// `hollow://`. A release build never registers that scheme, so the OS never
/// hands it one.
@visibleForTesting
Uri hollowLinkFromOs(Uri uri) =>
    uri.scheme == 'hollow-dev' ? uri.replace(scheme: 'hollow') : uri;

/// Receives hollow:// deep links from the OS (browser clicks, other apps) on
/// every platform via app_links, and routes them into the same flows the
/// in-chat link cards use. Links arriving before the shell is mounted, from a
/// cold-start protocol launch, are buffered and flushed when HollowShell calls
/// [notifyShellReady]. The forms handled are the ones hollow_link_utils.dart
/// parses.
class DeepLinkService {
  DeepLinkService._();
  static final DeepLinkService instance = DeepLinkService._();

  /// Set from main.dart on desktop: restores/focuses the window before any
  /// dialog appears — links often arrive while Hollow sits hidden in tray.
  Future<void> Function()? bringToForeground;

  ProviderContainer? _container;
  StreamSubscription<Uri>? _sub;
  ProviderSubscription<bool>? _lockSub;
  final List<Uri> _pending = [];
  bool _shellReady = false;

  /// Called once from main() right after the ProviderContainer exists, before
  /// runApp so the cold-start initial link is captured.
  Future<void> init(ProviderContainer container) async {
    attachContainer(container);

    // Self-heal the hollow:// registration on Windows every launch: covers
    // portable-zip users with no installer to write the keys, and moved
    // installs. HKCU only, so no admin needed.
    if (Platform.isWindows) {
      unawaited(_registerWindowsProtocol());
    }

    try {
      // uriLinkStream emits the initial cold-start link as well as links
      // delivered while running.
      _sub = AppLinks().uriLinkStream.listen(
        _onUri,
        onError: (Object e) {
          debugPrint('[HOLLOW] deep link stream error: $e');
        },
      );
    } catch (e) {
      debugPrint('[HOLLOW] deep link init failed: $e');
    }
  }

  /// The container half of [init], without the OS hooks, so a test can drive
  /// the routing on its own.
  @visibleForTesting
  void attachContainer(ProviderContainer container) {
    _container = container;
    _lockSub?.close();
    _lockSub = container.listen<bool>(appLockedProvider, (_, locked) {
      if (!locked) _flushPending();
    });
  }

  void dispose() {
    _sub?.cancel();
    _sub = null;
    _lockSub?.close();
    _lockSub = null;
    _lastOsUri = null;
    _lastOsAt = null;
  }

  /// HollowShell calls this once the launch unlock and the app lock are both
  /// settled: from here on links are handled live, and anything buffered
  /// during startup flushes now.
  void notifyShellReady() {
    _shellReady = true;
    _flushPending();
  }

  void _flushPending() {
    if (_pending.isEmpty) return;
    final queued = List.of(_pending);
    _pending.clear();
    for (final uri in queued) {
      _onUri(uri, replay: true);
    }
  }

  /// Nothing routes above the app lock: a link that lands while it is up waits
  /// for the unlock, as a notification tap does.
  bool get _locked => _container?.read(appLockedProvider) ?? false;

  /// Feeds a link in as if the OS had just delivered it. The relay hand-off
  /// replays the invite it parked here after the restart.
  void handleUrl(String url) {
    final uri = Uri.tryParse(url);
    if (uri != null) _onUri(uri, replay: true);
  }

  @visibleForTesting
  static DateTime Function() clock = DateTime.now;

  @visibleForTesting
  void debugOsLink(Uri uri) => _onUri(uri);

  /// iOS with scenes hands one link over twice (app_links' scene handler,
  /// then Flutter's fallback to its app-delegate openURL); a second copy this
  /// close is that, never a new tap.
  static const _osRepeatWindow = Duration(seconds: 1);
  Uri? _lastOsUri;
  DateTime? _lastOsAt;

  bool _osRepeat(Uri osUri) {
    final now = clock();
    final last = _lastOsAt;
    final repeat =
        osUri == _lastOsUri &&
        last != null &&
        now.difference(last) < _osRepeatWindow;
    _lastOsUri = osUri;
    _lastOsAt = now;
    return repeat;
  }

  /// [replay]: a link fed back in (the pending flush, the relay hand-off),
  /// never a repeat.
  void _onUri(Uri osUri, {bool replay = false}) {
    if (!replay && _osRepeat(osUri)) return;
    final uri = hollowLinkFromOs(osUri);
    if (!_shellReady || hollowNavigatorKey.currentState == null) {
      _pending.add(uri);
      return;
    }
    unawaited(
      _handle(uri).catchError((Object e) {
        debugPrint('[HOLLOW] deep link handling failed: $e');
      }),
    );
  }

  Future<void> _handle(Uri uri) async {
    // A Hollow Share link from an older client: the feature is gone, and a
    // dead link neither raises the window nor says anything.
    if (isRetiredHollowLink(uri.toString())) return;
    final link = classifyHollowLink(uri.toString());

    if (bringToForeground != null) {
      try {
        await bringToForeground!();
      } catch (_) {}
    }

    final context = hollowNavigatorKey.currentContext;
    if (context == null || !context.mounted || _locked) {
      _pending.add(uri);
      return;
    }

    if (link == null) {
      _toast('Unrecognized Hollow link', HollowToastType.error);
      return;
    }

    switch (link.type) {
      case HollowLinkType.serverInvite:
        await _confirmJoinServer(context, link);
      case HollowLinkType.roomInvite:
        await _confirmJoinRoom(context, link);
      case HollowLinkType.recovery:
        showJoinRecoveryPoolDialog(context, prefillLink: link.fullUrl);
      case HollowLinkType.conference:
        await _confirmJoinConference(context, link);
      case HollowLinkType.redeem:
        // No shop surface means no redeem dialog either: the link reads as
        // unrecognized. A store build (Apple 3.1.1 / Play) and an install
        // where the shop is merely put away look the same on purpose. The
        // effective gate, not the store verdict.
        if (!(_container?.read(shopAvailableProvider) ?? false)) {
          _toast('Unrecognized Hollow link', HollowToastType.error);
          return;
        }
        await showRedeemCodeDialog(context, link.id);
    }
  }

  Future<void> _confirmJoinServer(BuildContext context, HollowLink link) async {
    final container = _container;
    if (container != null &&
        container.read(ageGateProvider.notifier).hides(link.id)) {
      await showAgeRestrictedJoinDialog(
        context,
        container.read(ageGateModeProvider),
      );
      return;
    }
    final servers = _container?.read(serverListProvider);
    if (servers != null && servers[link.id] != null) {
      _toast('Already a member of this server', HollowToastType.info);
      return;
    }
    if (!await _relayReady(context, link)) return;
    if (!context.mounted) return;

    final confirmed = await _confirmDialog(
      context,
      title: 'Join Server?',
      body: 'You opened a server invite link. Join this server?',
      detail: link.id,
      confirmLabel: 'Join',
    );
    if (confirmed != true) return;
    if (container == null) return;
    try {
      // A phone lands on its Servers tab, where the join's row shows at once.
      // The "Joining server..." row on the Servers tab or the strip says so.
      await joinServerFromInvite(
        container.read,
        serverId: link.id,
        ownerPin: link.owner,
        joinKey: link.key,
      );
    } catch (e) {
      _toast('Failed to join server: $e', HollowToastType.error);
    }
  }

  Future<void> _confirmJoinConference(
    BuildContext context,
    HollowLink link,
  ) async {
    if (!await _relayReady(context, link)) return;
    if (!context.mounted) return;
    final container = _container;
    if (container == null) return;
    // One question: the link's own, or one that also names what is left.
    final answer = await confirmMeetingLinkJoin(
      context,
      container.read,
      confId: link.id,
      plainQuestion: () async =>
          await _confirmDialog(
            context,
            title: 'Join conference?',
            body: 'You opened a conference invite link. Ask to join this meeting?',
            detail: link.id,
            confirmLabel: 'Join',
          ) ==
          true,
    );
    if (!answer.go) return;

    if (Platform.isAndroid || Platform.isIOS) {
      // Mobile: the lobby lives in the Conferences screen — push it first.
      hollowNavigatorKey.currentState?.push(
        hollowMobileRoute(builder: (_) => const MobileConferencesRoute()),
      );
    } else {
      // Desktop: show the lobby in the Conferences center tab.
      container.read(conferenceProvider.notifier).openTab();
    }
    unawaited(
      container
          .read(conferenceProvider.notifier)
          .requestJoin(link.id, linkKey: link.key, answered: answer.answered)
          .catchError((_) {}),
    );
  }

  Future<void> _confirmJoinRoom(BuildContext context, HollowLink link) async {
    if (!await _relayReady(context, link)) return;
    if (!context.mounted) return;
    final confirmed = await _confirmDialog(
      context,
      title: 'Join Room?',
      body: 'You opened a room invite link. Join this room?',
      detail: link.id,
      confirmLabel: 'Join',
    );
    if (confirmed != true) return;
    _container?.read(roomProvider.notifier).join(link.fullUrl);
  }

  /// The relay dialog REPLACES the join confirm when a switch is needed: the
  /// user is answering the same question one step earlier.
  Future<bool> _relayReady(BuildContext context, HollowLink link) async {
    final container = _container;
    if (container == null) return true;
    return RelaySwitch.ofContainer(
      container,
    ).ensureRelayForInvite(context, link);
  }

  Future<bool?> _confirmDialog(
    BuildContext context, {
    required String title,
    required String body,
    required String detail,
    required String confirmLabel,
  }) {
    return showHollowDialog<bool>(
      context: context,
      builder: (dialogContext) {
        final hollow = HollowTheme.of(dialogContext);
        return HollowDialog(
          title: title,
          content: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                body,
                style: HollowTypography.body.copyWith(
                  color: hollow.textSecondary,
                ),
              ),
              const SizedBox(height: HollowSpacing.md),
              Text(
                detail,
                style: HollowTypography.monoSmall.copyWith(
                  color: hollow.textSecondary,
                ),
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ],
          ),
          actions: [
            HollowButton.ghost(
              onPressed: () => Navigator.of(dialogContext).pop(false),
              child: const Text('Cancel'),
            ),
            HollowButton.filled(
              onPressed: () => Navigator.of(dialogContext).pop(true),
              child: Text(confirmLabel),
            ),
          ],
        );
      },
    );
  }

  void _toast(String message, HollowToastType type) {
    final context = hollowNavigatorKey.currentContext;
    final overlay = hollowNavigatorKey.currentState?.overlay;
    if (context == null || overlay == null) return;
    HollowToast.show(context, message, type: type, overlayState: overlay);
  }

  /// Writes `HKCU\Software\Classes\hollow` via reg.exe, which is always
  /// present on Windows and avoids pinning a win32 package version.
  /// Idempotent and fire-and-forget.
  Future<void> _registerWindowsProtocol() async {
    try {
      final exe = Platform.resolvedExecutable;
      Future<void> reg(String key, List<String> args) async {
        await Process.run('reg', ['add', key, ...args, '/f']);
      }

      const root = r'HKCU\Software\Classes\hollow';
      await reg(root, ['/ve', '/d', 'URL:Hollow Protocol']);
      await reg(root, ['/v', 'URL Protocol', '/d', '']);
      await reg('$root\\DefaultIcon', ['/ve', '/d', '"$exe",0']);
      await reg('$root\\shell\\open\\command', ['/ve', '/d', '"$exe" "%1"']);
    } catch (e) {
      debugPrint('[HOLLOW] hollow:// registry registration failed: $e');
    }
  }
}
