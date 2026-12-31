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
  // Nobody talks in the AFK room.
  if (vc.isSilent) return false;
  return vc.getParticipants(fromServer, fromChannel).any((p) =>
      p.isNotEmpty && p != master && (device == null || p != device));
}

/// Asks before a voice-room join that would leave people behind, or leave a
/// meeting's call; true when the join should go ahead. Every surface that
/// joins a voice room calls this first, desktop and phone, and "Don't ask
/// again" (#106) silences it everywhere until Settings turns it on.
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
/// host for everyone in it; [leavesOtherMeeting]: another meeting we hold
/// (seated, stepped out or still knocking, [otherIsKnock]) is left.
/// [onAgreed] runs only when a question was shown and answered Switch.
Future<bool> confirmMeetingVoiceSwitch(
  Ref ref, {
  required String confId,
  bool starting = false,
  bool endsOwnMeeting = false,
  bool leavesOtherMeeting = false,
  bool otherIsKnock = false,
  VoidCallback? onAgreed,
}) {
  final context = hollowNavigatorKey.currentContext;
  // No screen to ask on: nothing on screen can be left behind either.
  if (context == null || !context.mounted) return Future.value(true);
  return _askBeforeLeaving(context, ref.read,
      serverId: conferenceServerId(confId),
      channelId: kConferenceChannelId,
      meeting: (
        starting: starting,
        endsOwn: endsOwnMeeting,
        leavesOther: leavesOtherMeeting || endsOwnMeeting,
        knock: otherIsKnock,
      ),
      onAgreed: onAgreed);
}

typedef _Meeting = ({bool starting, bool endsOwn, bool leavesOther, bool knock});
typedef _Question = ({
  String title,
  String message,
  String confirm,
  bool destructive,
  bool endsOwn,
});

/// The question a join asks, or null when it leaves nothing worth asking
/// about. [joining] names a voice room; a [meeting] switch words itself.
///
/// Between voice rooms it asks only when people are left behind. Crossing
/// between a voice room and a meeting asks whenever we sit in a call (#192:
/// an empty room is still somewhere we chose to wait), and so does leaving
/// another meeting we hold, seated or not.
_Question? _leaveQuestion(
  T Function<T>(ProviderListenable<T>) read, {
  required String serverId,
  required String channelId,
  String joining = '',
  _Meeting? meeting,
}) {
  final vc = read(voiceChannelProvider);
  final from = vc.currentServerId;
  final seatedElsewhere = from != null &&
      vc.currentChannelId != null &&
      !(from == serverId && vc.currentChannelId == channelId);
  final fromMeetingCall = seatedElsewhere && _isMeetingSid(from);
  final leavesMeeting = fromMeetingCall || (meeting?.leavesOther ?? false);
  final endsOwn = meeting?.endsOwn ?? false;
  final leaves = meeting != null
      ? seatedElsewhere || leavesMeeting || endsOwn
      : fromMeetingCall ||
          voiceSwitchLeavesPeople(
            vc,
            serverId: serverId,
            channelId: channelId,
            master: read(identityProvider).peerId ?? '',
            device: read(localDevicePeerIdProvider).valueOrNull,
          );
  if (!leaves) return null;
  final q = _switchQuestion(vc,
      joining: joining,
      meeting: meeting,
      room: seatedElsewhere && !fromMeetingCall ? _roomName(vc) : null,
      leavesMeeting: leavesMeeting);
  return (
    title: q.title,
    message: q.message,
    confirm: q.confirm,
    destructive: q.destructive,
    endsOwn: endsOwn,
  );
}

/// Whether [q] is asked at all: "Don't ask again" silences every switch but
/// ending our own meeting for everyone.
Future<bool> _shouldAsk(
    T Function<T>(ProviderListenable<T>) read, _Question q) async {
  if (q.endsOwn) return true;
  return read(askBeforeVoiceSwitchProvider.future)
      .catchError((_) => kAskBeforeVoiceSwitchDefault);
}

Future<bool> _showLeaveQuestion(
  BuildContext context,
  T Function<T>(ProviderListenable<T>) read,
  _Question q,
) {
  return showHollowConfirm(
    context: context,
    title: q.title,
    message: q.message,
    confirmLabel: q.confirm,
    destructive: q.destructive,
    optOutLabel: q.endsOwn ? null : "Don't ask again",
    onOptOut: q.endsOwn
        ? null
        : () => read(askBeforeVoiceSwitchProvider.notifier).setEnabled(false),
  );
}

/// Asks [_leaveQuestion]'s question, if any; true when the join goes ahead.
Future<bool> _askBeforeLeaving(
  BuildContext context,
  T Function<T>(ProviderListenable<T>) read, {
  required String serverId,
  required String channelId,
  String joining = '',
  _Meeting? meeting,
  VoidCallback? onAgreed,
}) async {
  final q = _leaveQuestion(read,
      serverId: serverId,
      channelId: channelId,
      joining: joining,
      meeting: meeting);
  if (q == null || !await _shouldAsk(read, q)) return true;
  if (!context.mounted) return false;
  final agreed = await _showLeaveQuestion(context, read, q);
  if (agreed) onAgreed?.call();
  return agreed;
}

/// Where we sit and which meeting we hold when a leave was agreed to: a join
/// that still finds the same goes ahead without asking again.
typedef MeetingLeaveSnapshot = ({
  String? serverId,
  String? channelId,
  String? meetingId,
});

MeetingLeaveSnapshot meetingLeaveSnapshot(
        VoiceChannelState vc, ConferenceState conf) =>
    (
      serverId: vc.currentServerId,
      channelId: vc.currentChannelId,
      meetingId: conf.activeConfId,
    );

/// The ONE question a meeting link asks: [plainQuestion] (the link's own
/// "join this meeting?") when joining leaves nothing, else a single question
/// that both joins and names what is left, so the knock does not ask again.
/// [answered] is set only for that merged question, for
/// [ConferenceNotifier.requestJoin]'s `answered`.
Future<({bool go, MeetingLeaveSnapshot? answered})> confirmMeetingLinkJoin(
  BuildContext context,
  T Function<T>(ProviderListenable<T>) read, {
  required String confId,
  required Future<bool> Function() plainQuestion,
}) async {
  final conf = read(conferenceProvider);
  final endsOwn =
      conf.meetingActive && conf.isHost && conf.activeConfId != confId;
  final q = _leaveQuestion(read,
      serverId: conferenceServerId(confId),
      channelId: kConferenceChannelId,
      meeting: (
        starting: false,
        endsOwn: endsOwn,
        leavesOther: endsOwn || holdsMeetingOtherThan(conf, confId),
        knock: conf.lobbyStatus == ConferenceLobbyStatus.waiting,
      ));
  if (q == null || !await _shouldAsk(read, q)) {
    return (go: await plainQuestion(), answered: null);
  }
  if (!context.mounted) return (go: false, answered: null);
  final snapshot =
      meetingLeaveSnapshot(read(voiceChannelProvider), read(conferenceProvider));
  final go = await _showLeaveQuestion(context, read, (
    title: q.endsOwn ? q.title : 'Join this meeting?',
    message: 'You opened a meeting invite link. ${q.message}',
    confirm: q.endsOwn ? 'End and join' : 'Join',
    destructive: q.destructive,
    endsOwn: q.endsOwn,
  ));
  return (go: go, answered: go ? snapshot : null);
}

bool _isMeetingSid(String serverId) =>
    serverId.startsWith(conferenceServerId(''));

String _roomName(VoiceChannelState vc) {
  final current = vc.currentChannelName;
  return current == null || current.isEmpty
      ? 'your current voice room'
      : '#$current';
}

/// The words of a switch into a voice room ([joining]) or a meeting. [room]
/// names the voice room we sit in, null when that is a meeting call or
/// nothing; [leavesMeeting]: another meeting we hold is left. "This one" never
/// reads as the meeting being left.
({String title, String message, String confirm, bool destructive})
    _switchQuestion(
  VoiceChannelState vc, {
  required String joining,
  _Meeting? meeting,
  String? room,
  required bool leavesMeeting,
}) {
  if (meeting == null) {
    // The meeting runs on and keeps our place: Rejoin brings us back.
    if (leavesMeeting) {
      return (
        title: 'Step out of the meeting?',
        message: "You'll step out of the meeting and join $joining. "
            'You can rejoin it later.',
        confirm: 'Switch',
        destructive: false,
      );
    }
    return (
      title: 'Switch voice room?',
      message: "You'll leave ${_roomName(vc)} and join $joining.",
      confirm: 'Switch',
      destructive: false,
    );
  }
  final verb = meeting.starting ? 'start' : 'join';
  if (meeting.endsOwn) {
    return (
      title: 'End your meeting?',
      message: room == null
          ? "You'll end your meeting for everyone in it and $verb this one."
          : "You'll leave $room, end your meeting for everyone in it and "
              '$verb this one.',
      confirm: 'End and switch',
      destructive: true,
    );
  }
  if (leavesMeeting && meeting.knock) {
    final then = meeting.starting ? 'start your own' : 'join this one';
    return (
      title: 'Switch meetings?',
      message: room == null
          ? "You'll stop waiting for the other meeting and $then."
          : "You'll leave $room, stop waiting for the other meeting and $then.",
      confirm: 'Switch',
      destructive: false,
    );
  }
  if (leavesMeeting) {
    final then = meeting.starting ? 'start your own' : 'join this one';
    return (
      title: 'Switch meetings?',
      message: room == null
          ? "You'll leave the meeting you're in and $then."
          : "You'll leave $room and the meeting you're in, then $then.",
      confirm: 'Switch',
      destructive: false,
    );
  }
  return (
    title: 'Leave the voice room?',
    message: "You'll leave ${room ?? _roomName(vc)} and $verb this meeting.",
    confirm: 'Switch',
    destructive: false,
  );
}
