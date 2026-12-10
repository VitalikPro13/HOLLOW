import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/conference_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart' show showEventToast;
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/relay_denial_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/components/hollow_dialog.dart';

/// Whether joining [serverId]/[channelId] would pull us out of a voice room
/// where someone else is talking with us. Moving from an empty room, or into
/// the room we are already in, leaves nobody behind.
///
/// The participant sets are DEVICE-keyed and hold us too, so both our id
/// forms ([master], [device]) are left out of the count.
bool voiceSwitchLeavesPeople(
  VoiceChannelState vc, {
  required String serverId,
  required String channelId,
  required String master,
  String? device,
}) {
  final fromServer = vc.currentServerId;
  final fromChannel = vc.currentChannelId;
  if (fromServer == null || fromChannel == null) return false;
  if (fromServer == serverId && fromChannel == channelId) return false;
  return vc.getParticipants(fromServer, fromChannel).any((p) =>
      p.isNotEmpty && p != master && (device == null || p != device));
}

/// Asks before a voice-room join that would leave people behind; true when the
/// join should go ahead. Every surface that joins a voice room calls this
/// first, desktop and phone, so switching asks in exactly one situation, and
/// "Don't ask again" (#106) silences it everywhere until Settings turns it on.
/// A server this relay refuses asks nothing and keeps the room we are in.
Future<bool> confirmVoiceRoomSwitch(
  BuildContext context,
  WidgetRef ref, {
  required String serverId,
  required String channelId,
  required String channelName,
}) async {
  if (ref.read(serverRelayDeniedProvider(serverId))) {
    // The server's own notice already says why when it is the one on screen.
    final noticeShown = ref.read(selectedServerProvider) == serverId;
    showEventToast(noticeShown ? kVoiceDeniedShortText : kServerDeniedText,
        kind: 'relay_denied_voice', id: serverId.toLowerCase());
    return false;
  }
  if (ref.read(serverElsewhereProvider(serverId)) != null) {
    showEventToast(kVoiceElsewhereText,
        kind: 'relay_elsewhere_voice', id: serverId.toLowerCase());
    return false;
  }
  // The opt-out saves after the caller may be gone; the container outlives it.
  final container = ProviderScope.containerOf(context, listen: false);
  return _askBeforeLeaving(context, container.read,
      serverId: serverId, channelId: channelId, joining: '#$channelName');
}

/// [confirmVoiceRoomSwitch] for a meeting's call (#175): starting one
/// ([starting]), joining one by its link, being let in, or taking our seat
/// again. The conference notifier asks it on every way in, desktop and phone
/// alike, before anything is left; the relay's verdict on the meeting is the
/// notifier's own to ask. [endsOwnMeeting]: the switch ends the meeting we
/// host for everyone in it. [onAgreed] runs only when a question was shown
/// and answered Switch.
Future<bool> confirmMeetingVoiceSwitch(
  Ref ref, {
  required String confId,
  bool starting = false,
  bool endsOwnMeeting = false,
  VoidCallback? onAgreed,
}) {
  final context = hollowNavigatorKey.currentContext;
  // No screen to ask on: nothing on screen can be left behind either.
  if (context == null || !context.mounted) return Future.value(true);
  return _askBeforeLeaving(context, ref.read,
      serverId: conferenceServerId(confId),
      channelId: kConferenceChannelId,
      meeting: (starting: starting, endsOwn: endsOwnMeeting),
      onAgreed: onAgreed);
}

/// The question itself, shared by voice rooms and meetings. [joining] names a
/// voice room; a [meeting] switch words itself.
Future<bool> _askBeforeLeaving(
  BuildContext context,
  T Function<T>(ProviderListenable<T>) read, {
  required String serverId,
  required String channelId,
  String joining = '',
  ({bool starting, bool endsOwn})? meeting,
  VoidCallback? onAgreed,
}) async {
  final vc = read(voiceChannelProvider);
  final leaves = voiceSwitchLeavesPeople(
    vc,
    serverId: serverId,
    channelId: channelId,
    master: read(identityProvider).peerId ?? '',
    device: read(localDevicePeerIdProvider).valueOrNull,
  );
  if (!leaves) return true;
  final ask = await read(askBeforeVoiceSwitchProvider.future)
      .catchError((_) => kAskBeforeVoiceSwitchDefault);
  if (!ask) return true;
  if (!context.mounted) return false;
  final q = _switchQuestion(vc, joining: joining, meeting: meeting);
  final agreed = await showHollowConfirm(
    context: context,
    title: q.title,
    message: q.message,
    confirmLabel: q.confirm,
    destructive: q.destructive,
    optOutLabel: "Don't ask again",
    onOptOut: () =>
        read(askBeforeVoiceSwitchProvider.notifier).setEnabled(false),
  );
  if (agreed) onAgreed?.call();
  return agreed;
}

/// The words of a switch: from a voice room or a meeting, into a voice room
/// ([joining]) or a meeting. "This one" never reads as the meeting being left.
({String title, String message, String confirm, bool destructive})
    _switchQuestion(
  VoiceChannelState vc, {
  required String joining,
  ({bool starting, bool endsOwn})? meeting,
}) {
  final current = vc.currentChannelName;
  final fromMeeting =
      vc.currentServerId?.startsWith(conferenceServerId('')) ?? false;
  final room = current == null || current.isEmpty
      ? 'your current voice room'
      : '#$current';
  if (meeting == null) {
    final leaving = fromMeeting ? "the meeting you're in" : room;
    return (
      title: 'Switch voice room?',
      message: "You'll leave $leaving and join $joining.",
      confirm: 'Switch',
      destructive: false,
    );
  }
  final verb = meeting.starting ? 'start' : 'join';
  if (fromMeeting && meeting.endsOwn) {
    return (
      title: 'End your meeting?',
      message: "You'll end your meeting for everyone in it and $verb this one.",
      confirm: 'End and switch',
      destructive: true,
    );
  }
  if (fromMeeting) {
    return (
      title: 'Switch meetings?',
      message: meeting.starting
          ? "You'll leave the meeting you're in and start your own."
          : "You'll leave the meeting you're in and join this one.",
      confirm: 'Switch',
      destructive: false,
    );
  }
  return (
    title: 'Switch voice room?',
    message: "You'll leave $room and $verb this meeting.",
    confirm: 'Switch',
    destructive: false,
  );
}
