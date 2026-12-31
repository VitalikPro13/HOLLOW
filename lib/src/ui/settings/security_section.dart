import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/app_relaunch.dart';
import 'package:hollow/src/core/device_proof_copy.dart' show kRestoreTitle;
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/duress_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/app_lock_service.dart';
import 'package:hollow/src/core/services/destroy_flow.dart';
import 'package:hollow/src/rust/api/identity.dart' as identity_api;
import 'package:hollow/src/core/providers/home_setup_provider.dart';
import 'package:hollow/src/core/providers/roster_provider.dart';
import 'package:hollow/src/core/providers/device_proof_provider.dart';
import 'package:hollow/src/rust/api/roster.dart' as roster_api;
import 'package:hollow/src/ui/dialogs/keychain_protection_dialogs.dart';
import 'package:hollow/src/ui/dialogs/mnemonic_dialog.dart';
import 'package:hollow/src/ui/dialogs/recovery_phrase_dialogs.dart';
import 'package:hollow/src/ui/dialogs/restore_chooser.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_list_row.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/settings/app_lock_card.dart';
import 'package:hollow/src/ui/settings/backup_section.dart';
import 'package:hollow/src/ui/settings/duress_section.dart';
import 'package:hollow/src/ui/settings/pages/security_page.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_shared.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Turning the lock off takes the duress code with it, and the dialog says so
/// when one is set: a code shown as set must always work.
const _kDuressGoesWithTheLock =
    ' Your duress code is removed as well, since there is no lock left to '
    'type it into.';

Future<bool> _duressCodeSet() async {
  try {
    return (await identity_api.duressStatus()).enabled;
  } catch (_) {
    return false;
  }
}

/// Which secrets a prompt asks for.
enum SecretAsk {
  /// The secret already set: to confirm it, or to turn it off.
  current,

  /// A new secret, typed twice.
  create,

  /// The current secret, then a new one typed twice.
  change,
}

/// The app password (or a phone's PIN) prompt. [onSubmit] runs INSIDE the
/// dialog with the current and the new secret (empty when not asked): the
/// confirm loads, a wrong current secret lands on its field, and nothing typed
/// is lost. Resolves to the secret that is now set (the new one for
/// [SecretAsk.create] and [SecretAsk.change]), or null on Cancel.
Future<String?> askSecretDialog(
  BuildContext context, {
  required String title,
  required SecretAsk ask,
  required String confirmLabel,
  required Future<void> Function(String current, String next) onSubmit,
  String? message,
  bool isPin = false,
  String cancelLabel = 'Cancel',
}) {
  return showHollowDialog<String>(
    context: context,
    builder: (_) => _SecretDialog(
      title: title,
      ask: ask,
      confirmLabel: confirmLabel,
      onSubmit: onSubmit,
      message: message,
      isPin: isPin,
      cancelLabel: cancelLabel,
    ),
  );
}

class _SecretDialog extends StatefulWidget {
  final String title;
  final SecretAsk ask;
  final String confirmLabel;
  final Future<void> Function(String current, String next) onSubmit;
  final String? message;
  final bool isPin;
  final String cancelLabel;

  const _SecretDialog({
    required this.title,
    required this.ask,
    required this.confirmLabel,
    required this.onSubmit,
    required this.message,
    required this.isPin,
    required this.cancelLabel,
  });

  @override
  State<_SecretDialog> createState() => _SecretDialogState();
}

class _SecretDialogState extends State<_SecretDialog> with HollowDialogAction {
  final _current = TextEditingController();
  final _next = TextEditingController();
  final _repeat = TextEditingController();
  String? _currentError;
  String? _nextError;
  String? _repeatError;

  bool get _asksCurrent => widget.ask != SecretAsk.create;
  bool get _asksNext => widget.ask != SecretAsk.current;
  String get _word => widget.isPin ? 'PIN' : 'password';
  String get _capWord => widget.isPin ? 'PIN' : 'Password';

  @override
  void dispose() {
    _current.dispose();
    _next.dispose();
    _repeat.dispose();
    super.dispose();
  }

  // A PIN or password is used exactly as typed, so nothing is trimmed.
  bool get _filled =>
      (!_asksCurrent || _current.text.isNotEmpty) &&
      (!_asksNext || (_next.text.isNotEmpty && _repeat.text.isNotEmpty));

  Future<void> _submit() async {
    if (actionRunning || !_filled) return;
    final current = _asksCurrent ? _current.text : '';
    final next = _asksNext ? _next.text : '';
    if (_asksNext && isShortPin(next)) {
      setState(() => _nextError = widget.isPin
          ? 'A PIN needs at least $kMinPinDigits digits.'
          : 'A password of only digits needs at least $kMinPinDigits of them.');
      return;
    }
    if (_asksNext && next != _repeat.text) {
      setState(() => _repeatError = "The ${_word}s don't match.");
      return;
    }
    Object? raw;
    final ok = await runDialogAction(() async {
      try {
        await widget.onSubmit(current, next);
      } catch (e) {
        raw = e;
        rethrow;
      }
    });
    if (!mounted) return;
    if (ok) {
      Navigator.of(context).pop(_asksNext ? next : current);
      return;
    }
    final error = raw;
    if (error != null && _asksCurrent && isWrongPasswordError(error)) {
      setState(() {
        _currentError = "That $_word isn't right.";
        actionError = null;
      });
    } else if (error != null &&
        _asksNext &&
        error.toString().contains('duress code')) {
      setState(() {
        _nextError = actionError;
        actionError = null;
      });
    }
  }

  void _clearErrors() {
    setState(() {
      _currentError = null;
      _nextError = null;
      _repeatError = null;
      actionError = null;
    });
  }

  Widget _field(
    TextEditingController controller,
    String label, {
    required String? errorText,
    bool autofocus = false,
    bool last = false,
  }) {
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        SettingsFieldLabel(label: label),
        const SizedBox(height: HollowSpacing.xs),
        HollowTextField(
          controller: controller,
          obscureText: true,
          autofocus: autofocus,
          keyboardType: widget.isPin ? TextInputType.number : null,
          inputFormatters:
              widget.isPin ? [FilteringTextInputFormatter.digitsOnly] : null,
          maxLength: widget.isPin ? 8 : null,
          showCounter: false,
          errorText: errorText,
          onChanged: (_) => _clearErrors(),
          onSubmitted: (_) =>
              last ? _submit() : FocusScope.of(context).nextFocus(),
        ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final change = widget.ask == SecretAsk.change;
    final fields = <Widget>[
      if (_asksCurrent)
        _field(_current, change ? 'Current $_word' : _capWord,
            errorText: _currentError,
            autofocus: true,
            last: !_asksNext),
      if (_asksNext) ...[
        _field(_next, change ? 'New $_word' : _capWord,
            errorText: _nextError, autofocus: !_asksCurrent),
        _field(_repeat, change ? 'Repeat the new $_word' : 'Repeat the $_word',
            errorText: _repeatError, last: true),
      ],
    ];
    return HollowDialog(
      title: widget.title,
      width: 420,
      busy: actionRunning,
      error: actionError,
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (widget.message != null) ...[
            HollowDialogText(widget.message!),
            const SizedBox(height: HollowSpacing.lg),
          ],
          for (var i = 0; i < fields.length; i++) ...[
            if (i > 0) const SizedBox(height: HollowSpacing.md),
            fields[i],
          ],
        ],
      ),
      actions: [
        HollowButton.ghost(
          onPressed: actionRunning ? null : () => Navigator.of(context).pop(),
          child: Text(widget.cancelLabel),
        ),
        HollowButton.filled(
          onPressed: _filled ? _submit : null,
          loading: actionRunning,
          child: Text(widget.confirmLabel),
        ),
      ],
    );
  }
}

/// Changes the app password or PIN, and every stored copy of it with it.
Future<void> changeAppLockSecret({
  required String current,
  required String next,
}) async {
  await withTypedSecret(() =>
      identity_api.changePassword(oldPassword: current, newPassword: next));
  final appLock = AppLockService();
  appLock.sessionSecret = next;
  await appLock.followSecretChange(next);
  // The biometric releases the secret it holds, so it follows the change.
  if (await appLock.isBiometricEnabled()) {
    await appLock.enableBiometric(next);
  }
}

String get _biometricName =>
    Platform.isIOS ? 'Face ID or Touch ID' : 'Fingerprint or face unlock';

/// The phone's first step: PIN or password. Null when dismissed.
Future<String?> _chooseLockType(BuildContext context) {
  final hollow = HollowTheme.of(context);
  return showHollowSheet<String>(
    context: context,
    builder: (ctx) => SafeArea(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Padding(
            padding: const EdgeInsets.symmetric(
                horizontal: HollowSpacing.lg, vertical: HollowSpacing.sm),
            child: Text('Choose a lock',
                style: HollowTypography.subheading
                    .copyWith(color: hollow.textPrimary)),
          ),
          HollowListRow(
            touch: true,
            title: 'PIN',
            subtitle: '$kMinPinDigits to 8 digits, quick to type',
            trailing: Icon(LucideIcons.chevronRight,
                size: 16, color: hollow.textSecondary),
            onTap: () => Navigator.pop(ctx, 'pin'),
          ),
          HollowListRow(
            touch: true,
            title: 'Password',
            subtitle: 'Anything you like, stronger',
            trailing: Icon(LucideIcons.chevronRight,
                size: 16, color: hollow.textSecondary),
            onTap: () => Navigator.pop(ctx, 'password'),
          ),
          // A biometric sits on top of a PIN or password rather than being a
          // lock of its own; it is listed so people know it exists.
          HollowListRow(
            touch: true,
            title: _biometricName,
            subtitle: 'Available once a PIN or password is set',
          ),
          const SizedBox(height: HollowSpacing.lg),
        ],
      ),
    ),
  );
}

/// Desktop: sets the app password. True once it is set, false on Cancel.
Future<bool> setAppPasswordFlow(BuildContext context) async {
  final passphrase = await askSecretDialog(
    context,
    title: 'Set app password',
    ask: SecretAsk.create,
    confirmLabel: 'Set password',
    message: 'Hollow asks for it whenever it locks. If you forget it, only '
        'your recovery phrase brings your identity back.',
    onSubmit: (_, next) async {
      // Silent start: the keystore holds the key where the platform has one,
      // and the secure-storage copy covers the rest, so the app lock is the
      // only prompt and a duress code typed there signs the wide scopes.
      await identity_api.enablePasswordProtection(
          password: next, requireOnLaunch: false);
      final appLock = AppLockService();
      appLock.sessionSecret = next;
      await appLock.storeLaunchSecret(next);
    },
  );
  return passphrase != null;
}

/// Phone: a PIN or a password, chosen first. The calls are the desktop's;
/// `requireOnLaunch` changes nothing where Rust has no platform keystore, and
/// the stored launch secret gives the silent start. Resolves to `pin` or
/// `password` once set, null when dismissed.
Future<String?> setPhoneLockFlow(BuildContext context) async {
  final type = await _chooseLockType(context);
  if (type == null || !context.mounted) return null;
  final isPin = type == 'pin';
  final secret = await askSecretDialog(
    context,
    title: isPin ? 'Set a PIN' : 'Set a password',
    ask: SecretAsk.create,
    isPin: isPin,
    confirmLabel: 'Turn on',
    message: 'Hollow asks for it whenever it locks. If you forget it, only '
        'your recovery phrase brings your identity back.',
    onSubmit: (_, next) async {
      await identity_api.enablePasswordProtection(
          password: next, requireOnLaunch: true);
      final appLock = AppLockService();
      await appLock.setLockType(type);
      // Any biometric secret stored before is stale now.
      await appLock.disableBiometric();
      appLock.sessionSecret = next;
      // Hollow starts on its own and the app lock is the prompt, so a duress
      // code typed there reaches the other devices even after a full close.
      await appLock.storeLaunchSecret(next);
    },
  );
  return secret == null ? null : type;
}

/// Kept for the legacy settings dialog, which still names it.
typedef SecurityTab = SecuritySettingsPage;

/// "Always relay calls": forces every real-time connection through the relay,
/// friends' too, so co-participants never see this device's IP address.
class AlwaysRelayCallsToggle extends ConsumerWidget {
  const AlwaysRelayCallsToggle({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return SettingsSwitchRow(
      title: 'Always relay calls',
      subtitle: kAlwaysRelaySubtitle,
      info: kAlwaysRelayInfo,
      value: ref.watch(alwaysRelayCallsProvider),
      onChanged: (val) async {
        final notifier = ref.read(alwaysRelayCallsProvider.notifier);
        try {
          await notifier.setEnabled(val);
        } catch (e) {
          if (context.mounted) {
            HollowToast.show(context, friendlyError(e),
                type: HollowToastType.error);
          }
          return;
        }
        if (notifier.needsRestart && context.mounted) {
          await _offerRestart(context, ref, 'Always relay calls');
        }
      },
    );
  }
}

/// New legs read the setting at once; a call already open keeps its route
/// until a restart, so a change during one offers it. A phone cannot relaunch
/// itself: it closes and is reopened.
Future<void> _offerRestart(
    BuildContext context, WidgetRef ref, String setting) async {
  final phone = Platform.isAndroid || Platform.isIOS;
  final inCall = ref.read(callProvider).status != CallStatus.idle ||
      ref.read(voiceChannelProvider).currentChannelId != null;
  if (!inCall) return;
  await showHollowConfirm(
    context: context,
    title: phone ? 'Close Hollow now?' : 'Restart Hollow now?',
    message: "$setting applies to new calls now. The call you're in keeps its "
        'route until Hollow restarts, and restarting ends it.',
    confirmLabel: phone ? 'Close Hollow' : 'Restart now',
    cancelLabel: 'Later',
    onConfirm: () => relaunchApp(),
  );
}

@visibleForTesting
const kAlwaysRelaySubtitle =
    'Nobody you talk to sees your IP address, except a friend whose storage '
    'box you use. Quality may drop a little.';

@visibleForTesting
const kAlwaysRelayInfo =
    'Calls, video, screen shares and files go through the relay instead of '
    "straight to the other person. They stay end-to-end encrypted, so the relay "
    "can't see or hear them. Files on a friend's storage box still come "
    'straight from the box. A call already open keeps its route until Hollow '
    'restarts.';

@visibleForTesting
const kPeerForwardingSubtitle =
    "Passes a share you watch on to viewers who can't reach it directly. Uses "
    'some upload.';

@visibleForTesting
const kPeerForwardingInfo =
    'The share stays end-to-end encrypted as it passes through your computer. '
    'You carry shares for your friends, and for everyone else only while '
    'Direct connections with non-friends is on.';

@visibleForTesting
const kPeerForwardingOffUnderRelay =
    "Always relay calls is on, so you don't carry shares for anyone.";

@visibleForTesting
const kDirectWithNonFriendsTitle = 'Direct connections with non-friends';

@visibleForTesting
const kDirectWithNonFriendsSubtitle =
    "When on, people who aren't your friends can see your IP address.";

/// The details behind the "i"; a computer also carries shares, so its copy
/// says what this does to that.
@visibleForTesting
String directWithNonFriendsInfo({required bool carriesShares}) =>
    'That covers server members and people in a meeting. While this is off, '
    'they reach you through the relay in calls, video, screen shares and '
    'files. Turned on, you connect to them directly when you can'
    '${carriesShares ? ', and with Help carry screen shares on you carry '
        'shares for them too' : ''}. A call already open keeps its route until '
    'Hollow restarts.';

/// "Direct connections with non-friends" (HOL-SEC-237): off by default, so a
/// call or data channel with anyone who is not a friend is relay-only.
class DirectWithNonFriendsToggle extends ConsumerWidget {
  const DirectWithNonFriendsToggle({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return SettingsSwitchRow(
      title: kDirectWithNonFriendsTitle,
      subtitle: kDirectWithNonFriendsSubtitle,
      info: directWithNonFriendsInfo(
          carriesShares:
              Platform.isWindows || Platform.isLinux || Platform.isMacOS),
      value: ref.watch(directWithNonFriendsProvider),
      onChanged: (val) async {
        final notifier = ref.read(directWithNonFriendsProvider.notifier);
        try {
          await notifier.setEnabled(val);
        } catch (e) {
          if (context.mounted) {
            HollowToast.show(context, friendlyError(e),
                type: HollowToastType.error);
          }
          return;
        }
        if (notifier.needsRestart && context.mounted) {
          await _offerRestart(context, ref, kDirectWithNonFriendsTitle);
        }
      },
    );
  }
}

/// "Help carry screen shares" (peer media forwarding): while watching a screen
/// share, this desktop may serve as a blind packet forwarder carrying the still
/// end-to-end encrypted stream to viewers who cannot connect directly. On by
/// default, desktop only. Carrying a share connects viewers to us directly, so
/// it serves friends, everyone only with "Direct connections with
/// non-friends", and nobody under "Always relay calls" (HOL-SEC-237).
class PeerForwardingToggle extends ConsumerWidget {
  const PeerForwardingToggle({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final relayed = ref.watch(alwaysRelayCallsProvider);
    return SettingsSwitchRow(
      title: 'Help carry screen shares',
      subtitle: relayed ? kPeerForwardingOffUnderRelay : kPeerForwardingSubtitle,
      // Forced off: the details would describe carrying that is not happening.
      info: relayed ? null : kPeerForwardingInfo,
      value: !relayed && ref.watch(peerForwardingProvider),
      onChanged: relayed ? null : (val) async {
        try {
          await ref.read(peerForwardingProvider.notifier).setEnabled(val);
        } catch (e) {
          if (context.mounted) {
            HollowToast.show(context, friendlyError(e),
                type: HollowToastType.error);
          }
        }
      },
    );
  }
}

/// The "App lock" section: the password, the idle lock, the cold-start prompt
/// and the duress code.
class SecurityAppLockSection extends ConsumerStatefulWidget {
  const SecurityAppLockSection({super.key});
  @override
  ConsumerState<SecurityAppLockSection> createState() =>
      _SecurityAppLockSectionState();
}

class _SecurityAppLockSectionState
    extends ConsumerState<SecurityAppLockSection> {
  bool _hasPassword = false;
  bool _hasOsKeychain = false;
  bool _hasLaunchSecret = false;
  bool _protectionLoading = true;

  /// False on a computer whose profile lives outside the OS's own data folder:
  /// nothing keeps the secret there, so Hollow always asks before it starts.
  bool _launchSecretAllowed = true;

  /// Windows or macOS on the OS's own data root: where locking the identity to
  /// this computer's keychain is offered at all.
  bool _keychainEligible = false;

  /// The status read failed: the controls stay hidden, since defaults would
  /// offer a password holder "Set password".
  bool _protectionFailed = false;

  // A phone's lock is a PIN or a password, optionally opened by a biometric
  // that stores the secret behind the OS prompt.
  static bool get _phone => Platform.isAndroid || Platform.isIOS;
  String? _lockType;
  bool _canBiometric = false;
  bool _biometricEnabled = false;

  bool get _isPin => _lockType == 'pin';
  String get _secretWord => _isPin ? 'PIN' : 'password';

  /// Hollow asks for the password before it starts: nothing holds the key for
  /// a silent start.
  bool get _askBeforeStart => !_hasOsKeychain && !_hasLaunchSecret;

  /// Nothing here may hold the secret for a silent start. A password key an
  /// older build cached in the keychain still can, until the person turns the
  /// prompt on.
  bool get _askForced => !_launchSecretAllowed && !_hasOsKeychain;

  @override
  void initState() {
    super.initState();
    _loadProtectionStatus();
  }

  Future<void> _loadProtectionStatus() async {
    try {
      final status = await identity_api.getIdentityProtectionStatus();
      final appLock = AppLockService();
      final launchSecret = await appLock.hasLaunchSecret();
      final launchSecretAllowed = _phone || appLock.launchSecretAllowed;
      var keychainEligible = false;
      if (!_phone) {
        try {
          keychainEligible = await identity_api.keychainDefaultEligible();
        } catch (_) {}
      }
      if (_phone) {
        _lockType = await appLock.getLockType();
        _canBiometric = await appLock.canUseBiometrics();
        _biometricEnabled = await appLock.isBiometricEnabled();
      }
      if (!mounted) return;
      // The one funnel every protection change already runs through, so the
      // duress row's availability can never lag behind this section's own
      // state. Past the first await: initState also calls this, and an
      // invalidate there asserts.
      ref.invalidate(identityProtectionProvider);
      setState(() {
        _hasPassword = status.hasPassword;
        _hasOsKeychain = status.hasOsKeychain;
        _hasLaunchSecret = launchSecret;
        _launchSecretAllowed = launchSecretAllowed;
        _keychainEligible = keychainEligible;
        _protectionLoading = false;
        _protectionFailed = false;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _protectionLoading = false;
        _protectionFailed = true;
      });
    }
  }

  void _retryProtectionStatus() {
    setState(() {
      _protectionLoading = true;
      _protectionFailed = false;
    });
    _loadProtectionStatus();
  }

  Widget _protectionFailedRow(String title) => SettingsRow(
        title: title,
        subtitle: "Couldn't read your lock settings",
        trailing: HollowButton.ghost(
          compact: true,
          touch: _phone,
          onPressed: _retryProtectionStatus,
          child: const Text('Try again'),
        ),
      );

  Future<void> _enablePassword() async {
    if (!await setAppPasswordFlow(context) || !mounted) return;
    await _loadProtectionStatus();
    if (!mounted) return;
    HollowToast.show(context, 'App lock enabled',
        type: HollowToastType.success);
  }

  Future<void> _toggleRequireOnLaunch(bool require) async {
    final appLock = AppLockService();
    try {
      if (require) {
        await identity_api.setRequirePasswordOnLaunch(require: true);
        await appLock.clearLaunchSecret();
      } else {
        // Turning the silent start back on needs the password itself, which
        // may not be in memory if this session was unlocked by the keystore.
        var secret = appLock.sessionSecret;
        if (secret == null) {
          secret = await askSecretDialog(
            context,
            title: 'Confirm your $_secretWord',
            ask: SecretAsk.current,
            isPin: _phone && _isPin,
            confirmLabel: 'Continue',
            onSubmit: (current, _) async {
              await withTypedSecret(
                  () => identity_api.unlockIdentity(password: current));
              appLock.sessionSecret = current;
            },
          );
          if (secret == null || !mounted) return;
        }
        await identity_api.setRequirePasswordOnLaunch(require: false);
        await appLock.storeLaunchSecret(secret);
      }
      if (!mounted) return;
      await _loadProtectionStatus();
    } catch (e) {
      if (!mounted) return;
      HollowToast.show(context,
          friendlyError(e, fallback: "Couldn't change the setting. Try again."),
          type: HollowToastType.error);
    }
  }

  /// Turning it on takes the recovery phrase; off asks once and goes back to a
  /// plain identity file.
  Future<void> _toggleKeychainLock(bool on) async {
    final done = on
        ? await showTurnOnKeychainDialog(context)
        : await showTurnOffKeychainDialog(context);
    if (!done || !mounted) return;
    await _loadProtectionStatus();
    if (!mounted) return;
    HollowToast.show(
        context,
        on
            ? 'Your identity is now locked to this computer.'
            : 'Your identity is no longer locked to this computer.',
        type: HollowToastType.success);
  }

  Future<void> _changePassword() async {
    final newPass = await askSecretDialog(
      context,
      title: 'Change password',
      ask: SecretAsk.change,
      confirmLabel: 'Change password',
      onSubmit: (current, next) =>
          changeAppLockSecret(current: current, next: next),
    );
    if (newPass == null || !mounted) return;
    HollowToast.show(context, 'Password changed',
        type: HollowToastType.success);
  }

  Future<void> _removePassword() async {
    final duressSet = await _duressCodeSet();
    if (!mounted) return;
    final pass = await askSecretDialog(
      context,
      title: 'Turn off the password',
      ask: SecretAsk.current,
      confirmLabel: 'Turn off',
      message: 'Your identity file stays on this computer unencrypted, so '
          'anyone using it can copy your identity.'
          '${duressSet ? _kDuressGoesWithTheLock : ''}',
      onSubmit: (current, _) async {
        await withTypedSecret(() =>
            identity_api.removePasswordProtection(password: current));
        await AppLockService().clearAll();
      },
    );
    if (pass == null || !mounted) return;
    await _loadProtectionStatus();
    if (!mounted) return;
    HollowToast.show(context, 'Password turned off',
        type: HollowToastType.success);
  }

  Future<void> _enablePhoneLock() async {
    final type = await setPhoneLockFlow(context);
    if (type == null || !mounted) return;
    await _loadProtectionStatus();
    if (!mounted) return;
    HollowToast.show(context, type == 'pin' ? 'PIN set' : 'Password set',
        type: HollowToastType.success);
  }

  Future<void> _changePhoneSecret() async {
    final isPin = _isPin;
    final newSecret = await askSecretDialog(
      context,
      title: 'Change $_secretWord',
      ask: SecretAsk.change,
      isPin: isPin,
      confirmLabel: 'Change',
      onSubmit: (current, next) =>
          changeAppLockSecret(current: current, next: next),
    );
    if (newSecret == null || !mounted) return;
    HollowToast.show(context, isPin ? 'PIN changed' : 'Password changed',
        type: HollowToastType.success);
  }

  Future<void> _removePhoneLock() async {
    final duressSet = await _duressCodeSet();
    if (!mounted) return;
    final secret = await askSecretDialog(
      context,
      title: 'Turn off the app lock',
      ask: SecretAsk.current,
      isPin: _isPin,
      confirmLabel: 'Turn off',
      message: duressSet ? _kDuressGoesWithTheLock.trim() : null,
      onSubmit: (current, _) async {
        await withTypedSecret(() =>
            identity_api.removePasswordProtection(password: current));
        await AppLockService().clearAll();
      },
    );
    if (secret == null || !mounted) return;
    await _loadProtectionStatus();
    if (!mounted) return;
    HollowToast.show(context, 'App lock removed',
        type: HollowToastType.success);
  }

  Future<void> _toggleBiometric(bool enable) async {
    final appLock = AppLockService();
    if (!enable) {
      await appLock.disableBiometric();
      await _loadProtectionStatus();
      return;
    }
    // The secret is stored behind the biometric gate, so it comes from this
    // session's capture or from the user, checked against the identity first.
    var secret = appLock.sessionSecret;
    if (secret == null) {
      if (!mounted) return;
      secret = await askSecretDialog(
        context,
        title: 'Enter your $_secretWord',
        ask: SecretAsk.current,
        isPin: _isPin,
        confirmLabel: 'Continue',
        onSubmit: (current, _) => withTypedSecret(
            () => identity_api.unlockIdentity(password: current)),
      );
    }
    if (secret == null || secret.isEmpty) return;
    // One live prompt, so a broken or cancelled sensor is never trusted.
    final ok = await appLock.promptBiometric();
    if (!ok) {
      if (mounted) {
        HollowToast.show(context, 'Biometric check failed',
            type: HollowToastType.error);
      }
      return;
    }
    await appLock.enableBiometric(secret);
    appLock.sessionSecret = secret;
    await _loadProtectionStatus();
    if (mounted) {
      HollowToast.show(context, 'Biometric unlock enabled',
          type: HollowToastType.success);
    }
  }

  List<Widget> _phoneLockRows() {
    final hollow = HollowTheme.of(context);
    if (!_hasPassword) {
      return [
        SettingsRow(
          title: 'App lock',
          subtitle: 'A PIN or password locks Hollow and encrypts your '
              'identity on this phone',
          trailing: HollowButton.filled(
            compact: true,
            onPressed: _enablePhoneLock,
            child: const Text('Turn on'),
          ),
        ),
      ];
    }
    return [
      SettingsRow(
        title: 'App lock',
        subtitleWidget: Text.rich(
          TextSpan(children: [
            TextSpan(text: 'On. ', style: TextStyle(color: hollow.success)),
            TextSpan(text: 'Opens with your $_secretWord.'),
          ]),
        ),
        trailing: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            HollowButton.ghost(
              compact: true,
              onPressed: _changePhoneSecret,
              child: const Text('Change'),
            ),
            const SizedBox(width: HollowSpacing.sm),
            HollowButton.ghost(
              compact: true,
              onPressed: _removePhoneLock,
              child: const Text('Turn off'),
            ),
          ],
        ),
      ),
      if (_canBiometric)
        SettingsSwitchRow(
          title: _biometricName,
          subtitle: 'Unlock without typing your $_secretWord',
          value: _biometricEnabled,
          onChanged: _toggleBiometric,
        ),
    ];
  }

  @override
  Widget build(BuildContext context) {
    if (_phone) {
      return SettingsSection(
        title: 'App lock',
        children: [
          if (_protectionLoading)
            const SettingsRow(
                title: 'App lock', trailing: HollowSpinner(delayed: true))
          else if (_protectionFailed)
            _protectionFailedRow('App lock')
          else ...[
            ..._phoneLockRows(),
            if (_hasPassword) ..._launchRows(),
          ],
          const DuressCodeCard(wideScopes: true),
          const SettingsNote(
            'Forgot it? Your recovery phrase brings your identity back.',
          ),
        ],
      );
    }
    return SettingsSection(
      title: 'App lock',
      children: [
        if (_protectionLoading)
          const SettingsRow(
              title: 'Password', trailing: HollowSpinner(delayed: true))
        else if (_protectionFailed)
          _protectionFailedRow('Password')
        else if (!_hasPassword)
          SettingsRow(
            title: 'Password',
            subtitle: 'Encrypts your identity file. Without one, anyone on '
                'this computer can copy it.',
            info: 'Hollow asks for the password whenever it locks. Your files '
                'on disk are protected with the same key as your messages.',
            trailing: HollowButton.filled(
              compact: true,
              onPressed: _enablePassword,
              child: const Text('Set password'),
            ),
          )
        else
          ..._passwordOnRows(),
        if (!_protectionLoading &&
            !_protectionFailed &&
            !_hasPassword &&
            (_hasOsKeychain || _keychainEligible))
          SettingsSwitchRow(
            title: 'Lock to this computer',
            subtitle:
                "A copy of your identity file won't open on another computer.",
            info: 'Hollow encrypts the file with a key ${keychainStoreName()} '
                'keeps for your account.',
            value: _hasOsKeychain,
            onChanged: _toggleKeychainLock,
          ),
        const DuressCodeCard(wideScopes: true),
        const SettingsNote(
          'Forgot the password? Your recovery phrase brings your identity '
          'back.',
        ),
      ],
    );
  }

  List<Widget> _passwordOnRows() {
    final hollow = HollowTheme.of(context);
    final duress = ref.watch(duressStatusProvider).valueOrNull;
    // A code set for the wider scopes cannot sign them at a cold start, and
    // that has to be said where the cold start is switched on.
    final duressGoesLocal = _askBeforeStart &&
        !(Platform.isAndroid || Platform.isIOS) &&
        (duress?.enabled ?? false) &&
        duress?.scope != kDuressScopeDevice;
    return [
      SettingsRow(
        title: 'Password',
        subtitleWidget: Text.rich(
          TextSpan(children: [
            TextSpan(text: 'On. ', style: TextStyle(color: hollow.success)),
            const TextSpan(
              text: 'Locks Hollow and encrypts your identity file on this '
                  'computer.',
            ),
          ]),
        ),
        trailing: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            HollowButton.ghost(
              compact: true,
              onPressed: _changePassword,
              child: const Text('Change'),
            ),
            const SizedBox(width: HollowSpacing.sm),
            HollowButton.ghost(
              compact: true,
              onPressed: _removePassword,
              child: const Text('Turn off'),
            ),
          ],
        ),
      ),
      ..._launchRows(),
      if (duressGoesLocal)
        const SettingsNote(
            'A duress code typed at that prompt destroys this computer only.'),
    ];
  }

  /// The idle lock and the cold-start prompt, once a lock exists.
  List<Widget> _launchRows() => [
        AppLockCard(hasPassword: _hasPassword),
        SettingsSwitchRow(
          title: 'Ask before Hollow starts',
          subtitle: _askForced
              ? "Always on for a profile outside Hollow's usual folder."
              : 'Hollow stays offline until you type the $_secretWord',
          info: _askForced
              ? 'Hollow stays offline until you type the $_secretWord.'
              : null,
          value: _askBeforeStart,
          onChanged: _askForced ? null : _toggleRequireOnLaunch,
        ),
      ];
}

/// Whether a device restored from a backup may join by nobody refusing it for
/// seven days. It sits in every observer's roster, so only the phrase changes it,
/// either way; a device that is not a member shows nothing.
class BackupWaitToggle extends ConsumerWidget {
  const BackupWaitToggle({super.key});

  Future<void> _change(BuildContext context, WidgetRef ref, bool allowed) async {
    if (!await showBackupWaitDialog(context, allowed: allowed)) return;
    ref.invalidate(rosterStatusProvider);
    if (!context.mounted) return;
    HollowToast.show(
      context,
      allowed
          ? 'Restored backups can join on their own again.'
          : 'Restored backups now need your approval or your phrase.',
      type: HollowToastType.success,
    );
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final status = ref.watch(rosterStatusProvider).valueOrNull;
    if (status == null || !status.member) return const SizedBox.shrink();
    return SettingsSwitchRow(
      title: 'Let restored backups join on their own',
      subtitle: 'A restored backup joins after seven days if none of your '
          'devices refuses it.',
      info: 'Off, a restored backup needs your approval from another device, '
          'or your recovery phrase. Changing this setting needs your recovery '
          'phrase.',
      value: status.backupWait,
      onChanged: (allowed) => _change(context, ref, allowed),
    );
  }
}

/// The "Recovery" section. The phrase is never stored (design ID-1), so it is
/// checked, never revealed; it also takes the identity back from every other
/// device. The backup file sits here too.
class SecurityRecoverySection extends ConsumerWidget {
  const SecurityRecoverySection({super.key});

  Future<void> _check(BuildContext context, WidgetRef ref) async {
    if (!await showCheckPhraseDialog(context)) return;
    await ref.read(homeSetupProvider.notifier).markPhraseSaved().catchError((_) {});
    if (!context.mounted) return;
    HollowToast.show(context, "That's your recovery phrase. Keep that copy safe.",
        type: HollowToastType.success);
  }

  Future<void> _removeOthers(BuildContext context, WidgetRef ref) async {
    // The section can leave the tree while the dialog is up; the container
    // outlives it.
    final container = ProviderScope.containerOf(context, listen: false);
    try {
      final status = await roster_api.rosterStatus();
      if (!context.mounted) return;
      final done = await showRecoverWithPhraseDialog(
        context,
        status: status,
        title: 'Remove devices with your recovery phrase',
        body: 'This device stays, with the devices you pick. Every other '
            "device is removed at once, a stolen one too, and it can't add "
            'itself back.',
        confirmLabel: 'Remove the rest',
        danger: true,
      );
      if (!done) return;
      askForRestoreChooser(container, fresh: false);
      container.invalidate(rosterStatusProvider);
      if (!context.mounted) return;
      HollowToast.show(context, 'Every other device was removed.',
          type: HollowToastType.success);
    } catch (e) {
      if (context.mounted) {
        HollowToast.show(context, friendlyError(e), type: HollowToastType.error);
      }
    }
  }

  Future<void> _confirmStored(BuildContext context, WidgetRef ref) async {
    try {
      final stored = await roster_api.storedPhraseForUpgrade();
      if (stored == null || !context.mounted) return;
      await showPhraseUpgradeDialog(context, stored);
    } catch (e) {
      if (context.mounted) {
        HollowToast.show(context, friendlyError(e), type: HollowToastType.error);
      }
    }
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final upgradePending = ref.watch(phraseUpgradePendingProvider).valueOrNull ?? false;
    final restoring = ref
            .watch(restoreChoicesProvider)
            .valueOrNull
            ?.servers
            .any(restorePending) ??
        false;
    return SettingsSection(
      title: 'Recovery',
      children: [
        if (upgradePending)
          SettingsRow(
            title: 'Confirm your recovery phrase',
            subtitle: 'Hollow still keeps an older copy. Confirm the phrase '
                'once to erase it.',
            trailing: HollowButton.outline(
              compact: true,
              onPressed: () => _confirmStored(context, ref),
              child: const Text('Confirm'),
            ),
          ),
        SettingsRow(
          title: 'Check your recovery phrase',
          subtitle: "Type it to make sure the copy you keep is right. Hollow "
              "doesn't store it.",
          trailing: HollowButton.outline(
            compact: true,
            onPressed: () => _check(context, ref),
            child: const Text('Check'),
          ),
        ),
        SettingsRow(
          title: 'Remove devices with your recovery phrase',
          subtitle: 'Keeps this device and the ones you pick, and removes '
              'every other device at once.',
          trailing: HollowButton.outline(
            danger: true,
            compact: true,
            onPressed: () => _removeOthers(context, ref),
            child: const Text('Use phrase'),
          ),
        ),
        if (restoring)
          SettingsRow(
            key: const ValueKey('restore-servers-row'),
            title: kRestoreTitle,
            subtitle: 'Hollow is still restoring some of your servers.',
            trailing: HollowButton.outline(
              compact: true,
              onPressed: () => showRestoreChooser(context),
              child: const Text('Open'),
            ),
          ),
        const BackupFileRow(),
      ],
    );
  }
}
