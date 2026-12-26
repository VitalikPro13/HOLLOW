import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/sibling_call_provider.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/camera_blur_provider.dart';
import 'package:hollow/src/core/providers/conference_provider.dart'
    show inActiveConferenceCallOf;
import 'package:hollow/src/core/providers/dm_navigation.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart' show ProviderRead;
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/dialogs/no_turn_dialog.dart';
import 'package:hollow/src/ui/dialogs/screen_share_dialog.dart';
import 'package:hollow/src/ui/shell/conference_actions.dart'
    show askMeetingHostBeforeDmCall;

/// What a DM call takes us out of, said on the ringing card and before a call
/// starts; null outside a voice room. A meeting's room is called "main", so the
/// meeting is named instead.
String? dmCallLeavesNote(ProviderRead read, {required bool answering}) {
  final vc = read(voiceChannelProvider);
  if (!vc.isInVoiceChannel) return null;
  if (inActiveConferenceCallOf(read)) {
    return answering
        ? 'Answering takes you out of the meeting'
        : 'Starting this call takes you out of the meeting.';
  }
  final room = '#${vc.currentChannelName ?? 'voice'}';
  return answering
      ? 'Answering will leave $room'
      : 'Starting this call will disconnect you from $room.';
}

/// Screen capture exists on the desktops only.
bool get callCanShareScreen =>
    Platform.isWindows || Platform.isLinux || Platform.isMacOS;

bool get _isPhone => Platform.isAndroid || Platform.isIOS;

/// Where the question below is open: a second press must not stack another. The
/// navigator, not a flag: one torn down with the question open never answers.
NavigatorState? _askingWithoutBlur;

/// Asked when blur kept the camera off. True ONLY for a press on "Use without
/// blur": Escape, a click outside, Android's back and the close button leave the
/// camera off like "Keep camera off" does.
Future<bool> _askWithoutBlur(BuildContext context, {required bool dm}) async {
  if (_askingWithoutBlur?.mounted ?? false) return false;
  _askingWithoutBlur = Navigator.of(context, rootNavigator: true);
  try {
    return await showHollowDialog<bool>(
          context: context,
          builder: (context) => HollowDialog(
            title: "Blur isn't working",
            showClose: true,
            width: 420,
            content: HollowDialogText(
                'Your camera stayed off. Without blur, '
                "${dm ? 'the other person' : 'everyone here'} sees what's "
                'behind you. This counts '
                '${dm ? 'for this call only' : 'only until you leave'}.'),
            actions: [
              HollowButton.ghost(
                onPressed: () => Navigator.of(context).pop(true),
                child: const Text('Use without blur'),
              ),
              HollowButton.filled(
                onPressed: () => Navigator.of(context).pop(false),
                child: const Text('Keep camera off'),
              ),
            ],
          ),
        ) ==
        true;
  } finally {
    _askingWithoutBlur = null;
  }
}

/// Turns your camera on or off in the DM call ([dm]) or the voice room,
/// whichever it is not when pressed. A camera that stays off (none, or another
/// app holds it) says so rather than leaving a button that did nothing.
Future<void> toggleCallCamera(BuildContext context, {required bool dm}) async {
  final container = ProviderScope.containerOf(context, listen: false);
  bool on() => dm
      ? container.read(callProvider).isVideoEnabled
      : container.read(voiceChannelProvider).isCameraOn;
  // A phone locked or left while its camera starts: it goes on by itself.
  bool coming() => dm
      ? container.read(callProvider.notifier).cameraComing
      : container.read(voiceChannelProvider.notifier).cameraComing;
  Future<void> turn(bool on, {bool withoutBlur = false}) => dm
      ? container
          .read(callProvider.notifier)
          .setVideo(on, withoutBlur: withoutBlur)
      : container
          .read(voiceChannelProvider.notifier)
          .setCamera(on, withoutBlur: withoutBlur);
  // Which call or room: an answer given late never reaches the next one.
  Object? where() {
    if (dm) return container.read(callProvider).callId;
    final vc = container.read(voiceChannelProvider);
    return vc.isInVoiceChannel
        ? (vc.currentServerId, vc.currentChannelId)
        : null;
  }

  final wasOn = on();
  final pressedIn = where();
  try {
    final refused = await container
        .read(cameraBlurNewsProvider.notifier)
        .refusedDuring(() => turn(!wasOn));
    if (refused && !wasOn && !on()) {
      if (!context.mounted) return;
      if (!await _askWithoutBlur(context, dm: dm)) return;
      if (on() || pressedIn == null || where() != pressedIn) return;
      await turn(true, withoutBlur: true);
    }
  } catch (e) {
    if (context.mounted) {
      HollowToast.show(
          context,
          friendlyError(e,
              fallback: wasOn
                  ? "Couldn't turn off the camera"
                  : "Couldn't turn on the camera"),
          type: HollowToastType.error);
    }
    return;
  }
  if (!wasOn && !on() && !coming() && context.mounted) {
    showNoCameraToast(context);
  }
}

void showNoCameraToast(BuildContext context) => HollowToast.show(
    context, 'No camera found, or another app is using it',
    type: HollowToastType.error);

/// THE way to start a DM call, from any surface (the header, a person's menu,
/// the Friends Manager): the TURN check, the leave-the-voice-room confirm
/// (issue #49), then the call, with its DM opened so the call has a home.
/// [beforeCall] runs once the user has committed, for a dialog to close.
Future<void> startDmCallFlow(
  BuildContext context,
  WidgetRef ref,
  String master, {
  bool withVideo = false,
  VoidCallback? beforeCall,
}) async {
  if (ref.read(peerBlockedProvider(master))) {
    HollowToast.show(context, 'Unblock this person to call them',
        type: HollowToastType.info);
    return;
  }
  final elsewhere = ref.read(callElsewhereProvider);
  if (elsewhere != null) {
    HollowToast.show(context, callElsewhereReason(elsewhere),
        type: HollowToastType.info);
    return;
  }
  if (!await ensureTurnForCall(context, ref)) return;
  if (!context.mounted) return;
  final hosting = hostsActiveMeeting(ref.read);
  final hostMeeting =
      await askMeetingHostBeforeDmCall(context, ref.read, answering: false);
  if (hostMeeting == null || !context.mounted) return;
  final leaves = dmCallLeavesNote(ref.read, answering: false);
  if (leaves != null && !hosting) {
    final confirmed = await showHollowConfirm(
      context: context,
      title: 'Start call?',
      message: leaves,
      confirmLabel: 'Start call',
    );
    if (!confirmed || !context.mounted) return;
  }
  // Captured before the navigation, which can unmount whatever opened this.
  final calls = ref.read(callProvider.notifier);
  if (!_isPhone) openDmConversation(ref, master);
  beforeCall?.call();
  try {
    await calls.startCall(master,
        withVideo: withVideo, hostMeeting: hostMeeting);
  } catch (_) {
    if (context.mounted) {
      HollowToast.show(context, "Couldn't start the call",
          type: HollowToastType.error);
    }
  }
}

/// Ends the DM call, or cancels it while it rings.
Future<void> leaveDmCall(BuildContext context, WidgetRef ref) async {
  try {
    await ref.read(callProvider.notifier).endCall();
  } catch (_) {
    if (context.mounted) {
      HollowToast.show(context, "Couldn't leave the call",
          type: HollowToastType.error);
    }
  }
}

/// Starts or stops our share in the DM call. A new share takes focus only when
/// nothing else holds it (D7).
Future<void> toggleDmScreenShare(BuildContext context, WidgetRef ref) async {
  final calls = ref.read(callProvider.notifier);
  if (ref.read(callProvider).isScreenSharing) {
    await calls.stopScreenShare();
    return;
  }
  final focus = ref.read(focusedDmSourceProvider.notifier);
  final me = ref.read(identityProvider).peerId ?? '';
  final selection = await showScreenShareDialog(context);
  if (selection == null) return;
  try {
    await calls.startScreenShare(
      sourceId: selection.sourceId,
      width: selection.width,
      height: selection.height,
      fps: selection.fps,
      shareAudio: selection.shareAudio,
      pid: selection.pid,
      windowHwnd: selection.windowHwnd,
      profile: selection.profile,
    );
  } catch (_) {
    if (context.mounted) {
      HollowToast.show(context, "Couldn't share your screen",
          type: HollowToastType.error);
    }
    return;
  }
  if (!context.mounted) return;
  if (focus.state.peerId == null && ref.read(callProvider).isScreenSharing) {
    focus.state = DmFocusedSource(peerId: me, type: 'screen');
  }
}

/// Moves our live share in the DM call to another screen or window (#172).
Future<void> changeDmShareSource(BuildContext context, WidgetRef ref) async {
  final calls = ref.read(callProvider.notifier);
  final selection = await showScreenShareDialog(context, changeSource: true);
  if (selection == null) return;
  final moved = await calls.switchScreenShareSource(selection.sourceId,
      pid: selection.pid, windowHwnd: selection.windowHwnd);
  if (!moved && context.mounted && ref.read(callProvider).isScreenSharing) {
    HollowToast.show(context, "Couldn't switch what you share",
        type: HollowToastType.error);
  }
}

/// Moves our live share in the voice room to another screen or window (#172).
Future<void> changeVcShareSource(BuildContext context, WidgetRef ref) async {
  final vc = ref.read(voiceChannelProvider.notifier);
  final selection = await showScreenShareDialog(context, changeSource: true);
  if (selection == null) return;
  final moved = await vc.switchScreenShareSource(selection.sourceId,
      pid: selection.pid, windowHwnd: selection.windowHwnd);
  if (!moved &&
      context.mounted &&
      ref.read(voiceChannelProvider).isScreenSharing) {
    HollowToast.show(context, "Couldn't switch what you share",
        type: HollowToastType.error);
  }
}

/// Starts or stops our share in the voice room.
Future<void> toggleVcScreenShare(BuildContext context, WidgetRef ref) async {
  final vc = ref.read(voiceChannelProvider.notifier);
  if (ref.read(voiceChannelProvider).isScreenSharing) {
    await vc.stopScreenShare();
    return;
  }
  final selection = await showScreenShareDialog(context);
  if (selection == null) return;
  try {
    await vc.startScreenShare(
      selection.sourceId,
      selection.width,
      selection.height,
      selection.fps,
      shareAudio: selection.shareAudio,
      pid: selection.pid,
      windowHwnd: selection.windowHwnd,
      profile: selection.profile,
    );
  } catch (_) {
    if (context.mounted) {
      HollowToast.show(context, "Couldn't share your screen",
          type: HollowToastType.error);
    }
  }
}
