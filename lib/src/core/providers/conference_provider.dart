import 'dart:async';

import 'package:hollow/src/core/friendly_error.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/sibling_call_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart'
    show showEventToast;
import 'package:hollow/src/core/providers/relay_denial_provider.dart';
import 'package:hollow/src/core/providers/selected_peer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart';
import 'package:hollow/src/core/providers/split_view_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/rust/api/conference.dart' as conference_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/chat/hollow_link_utils.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/dialogs/no_turn_dialog.dart';
import 'package:hollow/src/ui/shell/voice_room_switch.dart';

/// Whether the desktop center pane shows the Conferences tab
/// (Archive/Share tab pattern).
final conferenceTabOpenProvider = StateProvider<bool>((ref) => false);

/// A conference is a virtual server: this is the server_id the voice-channel
/// machinery sees for a given conference room.
String conferenceServerId(String confId) => 'conf:$confId';

/// The fixed channel id inside a conference's virtual server.
const String kConferenceChannelId = 'main';

/// Where the local user stands in the active meeting's lobby flow.
enum ConferenceLobbyStatus {
  /// No active meeting.
  none,

  /// Joiner: knock sent, waiting for the host to admit us.
  waiting,

  /// Joiner: the host declined (see [ConferenceState.denyReason]).
  denied,

  /// Joining the call now (transient): an admitted joiner, or a host who
  /// started the meeting, until the voice room seats us.
  admitted,

  /// Seated in the call (host or admitted joiner).
  inCall,

  /// Host: out of the call for a DM call while the meeting runs on, until
  /// they rejoin. Nothing rejoins by itself.
  steppedOut,
}

/// Dart-side room model wrapping the FFI [conference_api.ConferenceInfo].
class ConferenceRoom {
  final String confId;
  final String name;
  final bool waitingRoom;
  final bool hasAccessCode;
  final bool broadcastMode;

  /// Millisecond epoch.
  final int createdAt;

  /// The key the room's link carries next to its id.
  final String linkKey;

  const ConferenceRoom({
    required this.confId,
    required this.linkKey,
    required this.name,
    required this.waitingRoom,
    required this.hasAccessCode,
    required this.broadcastMode,
    required this.createdAt,
  });

  factory ConferenceRoom.fromInfo(conference_api.ConferenceInfo info) =>
      ConferenceRoom(
        confId: info.confId,
        linkKey: info.linkKey,
        name: info.name,
        waitingRoom: info.waitingRoom,
        hasAccessCode: info.hasAccessCode,
        broadcastMode: info.broadcastMode,
        createdAt: info.createdAt.toInt(),
      );

  String inviteLink(String relay) =>
      webConferenceInviteLink(confId, relay: relay, key: linkKey);
}

/// Someone knocking on the host's waiting room. Carries the display name and
/// avatar HASH from the join request (light announce — never blobs); the
/// friend badge is computed locally from the host's own friend list.
class WaitingEntry {
  final String peerId;
  final String displayName;
  final String avatarHash;
  final bool isFriend;

  const WaitingEntry({
    required this.peerId,
    required this.displayName,
    required this.avatarHash,
    required this.isFriend,
  });
}

class ConferenceState {
  /// This device's rooms (host side), newest first.
  final List<ConferenceRoom> rooms;
  final bool roomsLoaded;

  /// Why the room list failed to load, while it never has.
  final Object? roomsError;

  /// The meeting we're hosting or trying to join (null = none).
  final String? activeConfId;

  /// The key of the link we knocked with, kept for a retry with an access code.
  final String? activeLinkKey;
  final bool isHost;
  final ConferenceLobbyStatus lobbyStatus;

  /// Set when [lobbyStatus] is [ConferenceLobbyStatus.denied].
  final String? denyReason;

  /// Joiner-side lobby banner info (signed by the host, per the handshake).
  final String? hostPeerId;
  final String? hostName;
  final String? hostAvatarHash;

  /// Host side: knocks awaiting admit/deny.
  ///
  /// Meeting CHAT is not here: it rides `channelChatProvider` under the RAM-only
  /// `'conf:<id>:main'` key, so the drawer is the one conference chat surface.
  final List<WaitingEntry> waiting;

  /// The meeting this relay refused that a start or knock is asking about
  /// again, null when none: the screens show it as joining.
  final String? askingRelayFor;

  const ConferenceState({
    this.rooms = const [],
    this.roomsLoaded = false,
    this.roomsError,
    this.activeConfId,
    this.activeLinkKey,
    this.isHost = false,
    this.lobbyStatus = ConferenceLobbyStatus.none,
    this.denyReason,
    this.hostPeerId,
    this.hostName,
    this.hostAvatarHash,
    this.waiting = const [],
    this.askingRelayFor,
  });

  bool get meetingActive => activeConfId != null;

  /// Virtual server id of the active meeting ('' when none).
  String get activeServerId =>
      activeConfId == null ? '' : conferenceServerId(activeConfId!);

  ConferenceRoom? roomById(String confId) =>
      rooms.where((r) => r.confId == confId).firstOrNull;

  ConferenceState copyWith({
    List<ConferenceRoom>? rooms,
    bool? roomsLoaded,
    Object? roomsError,
    bool clearRoomsError = false,
    String? activeConfId,
    String? activeLinkKey,
    bool? isHost,
    ConferenceLobbyStatus? lobbyStatus,
    String? denyReason,
    String? hostPeerId,
    String? hostName,
    String? hostAvatarHash,
    List<WaitingEntry>? waiting,
    bool clearActive = false,
    String? askingRelayFor,
    bool clearAsking = false,
  }) {
    final nextRoomsError =
        clearRoomsError ? null : (roomsError ?? this.roomsError);
    final nextAsking =
        clearAsking ? null : (askingRelayFor ?? this.askingRelayFor);
    if (clearActive) {
      return ConferenceState(
        rooms: rooms ?? this.rooms,
        roomsLoaded: roomsLoaded ?? this.roomsLoaded,
        roomsError: nextRoomsError,
        askingRelayFor: nextAsking,
      );
    }
    return ConferenceState(
      rooms: rooms ?? this.rooms,
      roomsLoaded: roomsLoaded ?? this.roomsLoaded,
      roomsError: nextRoomsError,
      activeConfId: activeConfId ?? this.activeConfId,
      activeLinkKey: activeLinkKey ?? this.activeLinkKey,
      isHost: isHost ?? this.isHost,
      lobbyStatus: lobbyStatus ?? this.lobbyStatus,
      denyReason: denyReason ?? this.denyReason,
      hostPeerId: hostPeerId ?? this.hostPeerId,
      hostName: hostName ?? this.hostName,
      hostAvatarHash: hostAvatarHash ?? this.hostAvatarHash,
      waiting: waiting ?? this.waiting,
      askingRelayFor: nextAsking,
    );
  }
}

class ConferenceNotifier extends Notifier<ConferenceState> {
  @override
  ConferenceState build() => const ConferenceState();

  /// The start in flight: a second Start tap (or our own link opened twice)
  /// waits on it instead of stacking a second question (review F4).
  Future<void>? _starting;

  /// The voice room we agreed, at the knock, to leave for [confId]: being let
  /// in from that same room asks nothing more (review F3).
  ({String confId, String? serverId, String? channelId})? _leaveAgreed;

  ({String confId, String? serverId, String? channelId}) _roomNowFor(
      String confId) {
    final vc = ref.read(voiceChannelProvider);
    return (
      confId: confId,
      serverId: vc.currentServerId,
      channelId: vc.currentChannelId,
    );
  }

  /// Drops the answer given at [confId]'s knock once that knock or meeting
  /// ends, so a later knock never inherits it.
  void _forgetAgreed(String confId) {
    if (_leaveAgreed?.confId == confId) _leaveAgreed = null;
  }

  /// Open the desktop Conferences center tab: set our flag, clear every sibling
  /// tab and selection provider in one synchronous block, then refresh the rooms.
  void openTab() {
    final split = ref.read(splitViewProvider);
    if (split.isSplit) {
      ref.read(splitViewProvider.notifier).closeSplit();
    }
    setShellTab(ref.read, ShellTab.conference);
    ref.read(selectedServerProvider.notifier).state = null;
    ref.read(channelListProvider.notifier).clear();
    ref.read(selectedChannelProvider.notifier).state = null;
    ref.read(selectedPeerProvider.notifier).state = null;
    ref.read(serverSettingsOpenProvider.notifier).state = false;
    unawaited(loadRooms());
  }

  Future<void> loadRooms() async {
    // A retry reads as loading again, not as the failure it follows.
    if (state.roomsError != null) {
      state = state.copyWith(clearRoomsError: true);
    }
    try {
      final infos = await conference_api.conferenceList();
      state = state.copyWith(
        rooms: infos.map(ConferenceRoom.fromInfo).toList(),
        roomsLoaded: true,
        clearRoomsError: true,
      );
    } catch (e) {
      debugPrint('[HOLLOW-CONF] loadRooms failed: $e');
      // Rooms already on screen stay; only a list that never loaded fails.
      if (!state.roomsLoaded) state = state.copyWith(roomsError: e);
    }
  }

  /// Create a room. Empty [accessCode] means "no code". Throws when it fails,
  /// for the form to show while it is still open.
  Future<ConferenceRoom> createRoom({
    required String name,
    required bool waitingRoom,
    String? accessCode,
    bool broadcastMode = false,
  }) async {
    final info = await conference_api.conferenceUpsert(
      name: name,
      waitingRoom: waitingRoom,
      accessCode: (accessCode == null || accessCode.isEmpty)
          ? null
          : accessCode,
      broadcastMode: broadcastMode,
    );
    final room = ConferenceRoom.fromInfo(info);
    state = state.copyWith(rooms: [
      room,
      ...state.rooms.where((r) => r.confId != room.confId),
    ]);
    return room;
  }

  /// Update a room. [accessCode] follows the FFI COALESCE convention:
  /// null = keep the existing code, '' = clear it, value = set a new one.
  /// Throws when it fails, for the form to show while it is still open.
  Future<ConferenceRoom> updateRoom({
    required String confId,
    required String name,
    required bool waitingRoom,
    String? accessCode,
    required bool broadcastMode,
  }) async {
    final info = await conference_api.conferenceUpsert(
      confId: confId,
      name: name,
      waitingRoom: waitingRoom,
      accessCode: accessCode,
      broadcastMode: broadcastMode,
    );
    final room = ConferenceRoom.fromInfo(info);
    state = state.copyWith(
      rooms: [
        for (final r in state.rooms)
          if (r.confId == confId) room else r,
      ],
    );
    return room;
  }

  /// Delete a room — retires its link forever. Ends the meeting first when
  /// it's the one currently active. Throws when the delete fails, for the
  /// confirm to show.
  Future<void> deleteRoom(String confId) async {
    if (state.activeConfId == confId) {
      if (state.isHost) {
        await endMeeting();
      } else {
        await leaveMeeting();
      }
    }
    await conference_api.conferenceDelete(confId: confId);
    state = state.copyWith(
      rooms: state.rooms.where((r) => r.confId != confId).toList(),
    );
  }

  /// How long a start or join waits for the relay to answer being asked again.
  static const _askAgainFor = Duration(seconds: 4);

  /// One ask per meeting: a second tap or link waits on the first ask instead
  /// of sending its own, and the first caller alone acts on the answer.
  final Map<String, Future<bool>> _relayAsks = {};

  /// Asks the person dropped while they were still running.
  final Set<String> _droppedAsks = {};

  /// Whether a start, knock or rejoin of [confId] stops here: this relay still
  /// refuses it, or another caller's ask owns the answer. A refused meeting is
  /// left at once, so starting or joining it again is what asks the relay, about
  /// this meeting's room only; a lift answers within a round trip.
  Future<bool> _relayStillRefuses(String confId) async {
    final sid = conferenceServerId(confId);
    if (!ref.read(serverRelayDeniedProvider(sid))) return false;
    final pending = _relayAsks[confId];
    if (pending != null) {
      await pending;
      return true;
    }
    _droppedAsks.remove(confId);
    final ask = _askRelayAgain(confId);
    _relayAsks[confId] = ask;
    state = state.copyWith(askingRelayFor: confId);
    try {
      final refused = await ask;
      if (_droppedAsks.remove(confId)) return true;
      if (refused) {
        showEventToast(kMeetingDeniedText,
            kind: 'relay_denied_meeting', id: sid);
        // A meeting we still hold cannot seat anyone through this relay.
        await leaveRefusedMeeting(confId);
      }
      return refused;
    } finally {
      _relayAsks.remove(confId);
      if (state.askingRelayFor == confId) {
        state = state.copyWith(clearAsking: true);
      }
    }
  }

  /// True when the relay still refuses [confId] once asked. The ask is not
  /// awaited: the wait below is bounded even if the node never answers it.
  Future<bool> _askRelayAgain(String confId) async {
    final sid = conferenceServerId(confId);
    bool refused() => ref.read(serverRelayDeniedProvider(sid));
    unawaited(Future.sync(() => network_api.retryRelayDenial(room: sid))
        .catchError((_) {}));
    final until = DateTime.now().add(_askAgainFor);
    while (refused() &&
        !_droppedAsks.contains(confId) &&
        DateTime.now().isBefore(until)) {
      await Future<void>.delayed(const Duration(milliseconds: 100));
    }
    return refused();
  }

  /// Drops the running ask: whatever the relay answers, nothing starts.
  void dropRelayAsk() {
    final confId = state.askingRelayFor;
    if (confId == null) return;
    _droppedAsks.add(confId);
    state = state.copyWith(clearAsking: true);
  }

  /// Leaves the active meeting [confId] because this relay refuses it, at any
  /// stage (seated, stepped out, waiting or joining); a host ends it.
  Future<void> leaveRefusedMeeting(String confId) async {
    if (state.activeConfId != confId) return;
    if (state.isHost) {
      await endMeeting();
    } else {
      await leaveMeeting();
    }
  }

  /// Toasts why a meeting's call cannot start now, if it cannot.
  bool _callBlocksMeeting() {
    if (ref.read(callProvider).status != CallStatus.idle) {
      _toast('Leave your call first', HollowToastType.error);
      return true;
    }
    final elsewhere = ref.read(callElsewhereProvider);
    if (elsewhere != null) {
      _toast(callElsewhereReason(elsewhere), HollowToastType.info);
      return true;
    }
    return false;
  }

  /// (Host) start a meeting for [room] and join its call.
  ///
  /// [answered]: a leave the caller already asked about (a meeting link's one
  /// question); it counts only while we still sit where it was asked.
  Future<void> startMeeting(ConferenceRoom room,
      {MeetingLeaveSnapshot? answered}) {
    final running = _starting;
    if (running != null) return running;
    final start = _startMeeting(room, answered);
    _starting = start;
    return start.whenComplete(() {
      if (identical(_starting, start)) _starting = null;
    });
  }

  bool _holdsMeetingOtherThan(String confId) =>
      holdsMeetingOtherThan(state, confId);

  /// Whether [answered] was asked from where we still are.
  bool _alreadyAnswered(MeetingLeaveSnapshot? answered) =>
      answered != null &&
      answered == meetingLeaveSnapshot(ref.read(voiceChannelProvider), state);

  bool get _knocking => state.lobbyStatus == ConferenceLobbyStatus.waiting;

  bool _inOrJoining(String confId) =>
      state.activeConfId == confId &&
      (state.lobbyStatus == ConferenceLobbyStatus.inCall ||
          state.lobbyStatus == ConferenceLobbyStatus.admitted);

  Future<void> _startMeeting(
      ConferenceRoom room, MeetingLeaveSnapshot? answered) async {
    if (state.activeConfId == room.confId &&
        meetingOutOfSeat(state, ref.read(voiceChannelProvider))) {
      if (await _relayStillRefuses(room.confId)) return;
      return rejoin(answered: answered);
    }
    if (_callBlocksMeeting()) return;
    if (_inOrJoining(room.confId)) return; // Already in it, or joining it.
    // The voice join would decline on its own, after the meeting started.
    if (!await ensureTurnForCallFromRef(ref)) return;
    if (await _relayStillRefuses(room.confId)) return;
    if (!_alreadyAnswered(answered) &&
        !await confirmMeetingVoiceSwitch(ref,
        confId: room.confId,
        starting: true,
        endsOwnMeeting: state.meetingActive &&
            state.isHost &&
            state.activeConfId != room.confId,
        leavesOtherMeeting: _holdsMeetingOtherThan(room.confId),
        otherIsKnock: _knocking)) {
      return;
    }
    // The question waits on a person: whatever changed meanwhile wins.
    if (_callBlocksMeeting() || _inOrJoining(room.confId)) return;
    if (state.meetingActive) {
      // Hosting/attending another meeting — leave it first.
      if (state.isHost) {
        await endMeeting();
      } else {
        await leaveMeeting();
      }
    }

    final myId = ref.read(identityProvider).peerId ?? '';
    final (displayName, avatarHash) = _ownProfileLight();
    try {
      await conference_api.conferenceStart(
        confId: room.confId,
        hostDisplayName: displayName,
        hostAvatarHash: avatarHash,
      );
    } catch (e) {
      _toast(
          friendlyError(e, fallback: "Couldn't start the meeting. Try again."),
          HollowToastType.error);
      return;
    }
    _clearConfChat(room.confId);
    state = state.copyWith(
      activeConfId: room.confId,
      isHost: true,
      lobbyStatus: ConferenceLobbyStatus.admitted,
      hostPeerId: myId,
      hostName: displayName,
      waiting: const [],
    );
    if (await _takeSeatOrGiveUp(room.confId) &&
        state.activeConfId == room.confId) {
      state = state.copyWith(lobbyStatus: ConferenceLobbyStatus.inCall);
    }
  }

  /// How long the meeting's voice room may take to seat us.
  static const _seatTimeout = Duration(seconds: 20);
  static const _seatFailed = "Couldn't join the meeting's call. Try again.";

  /// (Host) leaves the meeting's call for a DM call; the meeting runs on.
  Future<void> stepOut() async {
    final confId = state.activeConfId;
    if (confId == null) return;
    state = state.copyWith(lobbyStatus: ConferenceLobbyStatus.steppedOut);
    await _leaveVoiceIfInConference(confId);
  }

  /// Takes our seat in the active meeting's call again after stepping out.
  Future<void> rejoin({MeetingLeaveSnapshot? answered}) async {
    final confId = state.activeConfId;
    if (confId == null ||
        !meetingOutOfSeat(state, ref.read(voiceChannelProvider))) {
      return;
    }
    if (await _relayStillRefuses(confId)) return;
    if (_callBlocksMeeting() || !await ensureTurnForCallFromRef(ref)) return;
    if (!_alreadyAnswered(answered) &&
        !await confirmMeetingVoiceSwitch(ref, confId: confId)) {
      return;
    }
    if (state.activeConfId != confId || _callBlocksMeeting()) return;
    state = state.copyWith(lobbyStatus: ConferenceLobbyStatus.admitted);
    if (await _takeSeatOrGiveUp(confId, keepMeeting: true) &&
        state.activeConfId == confId) {
      state = state.copyWith(lobbyStatus: ConferenceLobbyStatus.inCall);
    }
  }

  /// Joins the meeting's voice room and waits until it seats us. When it
  /// never does, the meeting is ended or left again (a toast says why), so the
  /// screen is never stuck on "Joining the meeting"; with [keepMeeting] the
  /// meeting stays and we are stepped out again.
  Future<bool> _takeSeatOrGiveUp(String confId,
      {bool keepMeeting = false}) async {
    final sid = conferenceServerId(confId);
    bool seated(VoiceChannelState vc) =>
        vc.currentServerId == sid &&
        vc.currentChannelId == kConferenceChannelId;
    final seatedNow = Completer<void>();
    final sub = ref.listen<bool>(voiceChannelProvider.select(seated),
        (_, next) {
      if (next && !seatedNow.isCompleted) seatedNow.complete();
    });
    Object? failure;
    try {
      await ref
          .read(voiceChannelProvider.notifier)
          .joinChannel(sid, kConferenceChannelId);
      var seat = seated(ref.read(voiceChannelProvider));
      // joinChannel returns quietly when it declines, and it already said why.
      if (!seat && ref.read(callProvider).status == CallStatus.idle) {
        await seatedNow.future.timeout(_seatTimeout);
        seat = true;
      }
      if (seat) {
        // Left while the seat was on its way: give the voice room back.
        if (state.activeConfId == confId) return true;
        await _leaveVoiceIfInConference(confId);
        return false;
      }
    } on TimeoutException {
      failure = const FriendlyException(_seatFailed);
    } catch (e) {
      failure = e;
    } finally {
      sub.close();
    }
    if (state.activeConfId == confId) {
      if (keepMeeting) {
        await _leaveVoiceIfInConference(confId);
        state = state.copyWith(lobbyStatus: ConferenceLobbyStatus.steppedOut);
      } else if (state.isHost) {
        await endMeeting();
      } else {
        await leaveMeeting();
      }
    }
    if (failure != null) {
      _toast(
          friendlyError(failure, fallback: _seatFailed),
          HollowToastType.error);
    }
    return false;
  }

  /// (Host) end the meeting for everyone. The room + link survive.
  Future<void> endMeeting() async {
    final confId = state.activeConfId;
    if (confId == null || !state.isHost) return;
    _forgetAgreed(confId);
    await _leaveVoiceIfInConference(confId);
    try {
      await conference_api.conferenceEnd(confId: confId);
    } catch (e) {
      debugPrint('[HOLLOW-CONF] conferenceEnd failed: $e');
    }
    _clearConfChat(confId);
    state = state.copyWith(clearActive: true);
  }

  /// (Joiner) knock on a conference: enters the relay room and sends the join
  /// request, sealed under [linkKey] from the meeting link (a retry with an access
  /// code reuses the one it knocked with). Progress arrives via
  /// ConferenceLobbyInfo / Admitted / Denied.
  ///
  /// [answered]: the leave a meeting link's one question already covered.
  Future<void> requestJoin(String confId,
      {String? linkKey,
      String? accessCode,
      MeetingLeaveSnapshot? answered}) async {
    if (_callBlocksMeeting()) return;
    final key = linkKey ??
        (state.activeConfId == confId ? state.activeLinkKey : null);
    // A meeting made before 0.12 has an id that names no host, and a link made
    // before its key existed cannot seal a knock, so Rust knocks on neither.
    if (!_hostPinnedConfId.hasMatch(confId) ||
        key == null ||
        !_linkKeyShape.hasMatch(key)) {
      _toast('This meeting link is from before the update. Ask the host for a new one.',
          HollowToastType.error);
      return;
    }
    // Knocking is pointless when the call it leads to cannot start.
    if (!await ensureTurnForCallFromRef(ref)) return;

    // Self-check: our OWN room's link means "start the meeting", not "knock on
    // our own door" (the host handler ignores self-knocks, so it would wait forever).
    if (!state.roomsLoaded) await loadRooms();
    final ownRoom = state.roomById(confId);
    if (ownRoom != null) {
      if (state.activeConfId == confId && state.isHost) {
        if (await _relayStillRefuses(confId)) return;
        return rejoin(answered: answered);
      }
      _toast('This is your room. Starting the meeting',
          HollowToastType.info);
      await startMeeting(ownRoom, answered: answered);
      return;
    }
    if (await _relayStillRefuses(confId)) return;
    if (state.activeConfId != confId) _leaveAgreed = null;
    // Asked once per meeting: a wrong-code retry keeps the first answer.
    if (state.activeConfId != confId && _alreadyAnswered(answered)) {
      _leaveAgreed = _roomNowFor(confId);
    } else if (state.activeConfId != confId &&
        !await confirmMeetingVoiceSwitch(ref,
            confId: confId,
            endsOwnMeeting: state.meetingActive && state.isHost,
            leavesOtherMeeting: _holdsMeetingOtherThan(confId),
            otherIsKnock: _knocking,
            onAgreed: () => _leaveAgreed = _roomNowFor(confId))) {
      return;
    }
    // The question waits on a person: a call that started meanwhile wins.
    if (_callBlocksMeeting()) {
      _forgetAgreed(confId);
      return;
    }
    if (state.meetingActive && state.activeConfId != confId) {
      if (state.isHost) {
        await endMeeting();
      } else {
        await leaveMeeting();
      }
    }

    final retrying = state.activeConfId == confId;
    state = state.copyWith(
      activeConfId: confId,
      activeLinkKey: key,
      isHost: false,
      lobbyStatus: ConferenceLobbyStatus.waiting,
      denyReason: null,
      // Keep the lobby banner info across a wrong-code retry.
      hostPeerId: retrying ? state.hostPeerId : null,
      hostName: retrying ? state.hostName : null,
      hostAvatarHash: retrying ? state.hostAvatarHash : null,
      waiting: const [],
    );
    if (!retrying) _clearConfChat(confId);

    final (displayName, avatarHash) = _ownProfileLight();
    try {
      await conference_api.conferenceRequestJoin(
        confId: confId,
        linkKey: key,
        displayName: displayName,
        avatarHash: avatarHash,
        accessCode: accessCode,
      );
    } catch (e) {
      if (state.activeConfId == confId) {
        state = state.copyWith(
          lobbyStatus: ConferenceLobbyStatus.denied,
          denyReason: 'request_failed',
        );
      }
      debugPrint('[HOLLOW-CONF] requestJoin failed: $e');
    }
  }

  /// (Host) admit a waiting-room entry — Rust commits the MLS add.
  Future<void> admit(String peerId) async {
    final confId = state.activeConfId;
    if (confId == null || !state.isHost) return;
    try {
      await conference_api.conferenceAdmit(confId: confId, peerId: peerId);
    } catch (e) {
      _toast(friendlyError(e, fallback: "Couldn't let them in. Try again."),
          HollowToastType.error);
      return;
    }
    state = state.copyWith(
      waiting: state.waiting.where((w) => w.peerId != peerId).toList(),
    );
  }

  /// (Host) decline a waiting-room entry.
  Future<void> deny(String peerId) async {
    final confId = state.activeConfId;
    if (confId == null || !state.isHost) return;
    try {
      await conference_api.conferenceDeny(
          confId: confId, peerId: peerId, reason: 'declined');
    } catch (e) {
      debugPrint('[HOLLOW-CONF] deny failed: $e');
    }
    state = state.copyWith(
      waiting: state.waiting.where((w) => w.peerId != peerId).toList(),
    );
  }

  /// Leave the active meeting (joiner, or a host abandoning the lobby flow
  /// without ending for everyone — v1 hosts use [endMeeting]).
  Future<void> leaveMeeting() async {
    final confId = state.activeConfId;
    if (confId == null) return;
    _forgetAgreed(confId);
    await _leaveVoiceIfInConference(confId);
    try {
      await conference_api.conferenceLeave(confId: confId);
    } catch (e) {
      debugPrint('[HOLLOW-CONF] conferenceLeave failed: $e');
    }
    _clearConfChat(confId);
    state = state.copyWith(clearActive: true);
  }

  /// Wipe a meeting's RAM state, chat and tracked remote participants, on
  /// start/leave/end: a previous meeting's members otherwise linger as stale
  /// tiles, and restarting the room reuses the same virtual server id.
  void _clearConfChat(String confId) {
    final sid = conferenceServerId(confId);
    ref.read(channelChatProvider.notifier).clearServerCache(sid);
    ref.read(voiceChannelProvider.notifier).clearServerParticipants(sid);
  }

  void onJoinRequest(
      String confId, String peerId, String displayName, String avatarHash) {
    if (!state.isHost || state.activeConfId != confId) return;
    if (state.waiting.any((w) => w.peerId == peerId)) return;
    // Friend badge from OUR OWN friend list only (no graph queries): collapse
    // the knocking device to its master identity first.
    final master = ref.read(deviceLinkProvider).identityOf(peerId);
    final isFriend = ref.read(friendsProvider)[master]?.status == 'accepted';
    state = state.copyWith(waiting: [
      ...state.waiting,
      WaitingEntry(
        peerId: peerId,
        displayName: displayName,
        avatarHash: avatarHash,
        isFriend: isFriend,
      ),
    ]);
  }

  /// Rust emits lobby info, ended and kicked only from the host the meeting id
  /// names, and hands over that host's master, so the first one is the host.
  void onLobbyInfo(
      String confId, String hostPeerId, String hostName, String hostAvatarHash) {
    if (state.activeConfId != confId || state.isHost) return;
    final known = state.hostPeerId;
    if (known != null &&
        known.isNotEmpty &&
        !ref.read(deviceLinkProvider).sameIdentity(hostPeerId, known)) {
      return;
    }
    state = state.copyWith(
      hostPeerId: hostPeerId,
      hostName: hostName,
      hostAvatarHash: hostAvatarHash,
    );
  }

  /// (Joiner) admitted — the conference MLS Welcome landed; join the call.
  Future<void> onAdmitted(String confId) async {
    if (state.activeConfId != confId || state.isHost) return;
    // We may have joined a busy voice room, or been joined, while we waited;
    // the room we already agreed to leave at the knock asks nothing more.
    final agreed = _leaveAgreed == _roomNowFor(confId);
    _leaveAgreed = null;
    if (!agreed && !await confirmMeetingVoiceSwitch(ref, confId: confId)) {
      // Let in but not seated: the meeting stays one Rejoin away.
      if (state.activeConfId == confId && !state.isHost) {
        state = state.copyWith(lobbyStatus: ConferenceLobbyStatus.steppedOut);
      }
      return;
    }
    if (state.activeConfId != confId || state.isHost) return;
    if (_callBlocksMeeting()) {
      state = state.copyWith(lobbyStatus: ConferenceLobbyStatus.steppedOut);
      return;
    }
    state = state.copyWith(lobbyStatus: ConferenceLobbyStatus.admitted);
    if (await _takeSeatOrGiveUp(confId) && state.activeConfId == confId) {
      state = state.copyWith(lobbyStatus: ConferenceLobbyStatus.inCall);
    }
  }

  void onDenied(String confId, String reason) {
    if (state.activeConfId != confId || state.isHost) return;
    // A wrong code is retried as the same knock; any other refusal ends it.
    if (reason != 'wrong_code') _forgetAgreed(confId);
    state = state.copyWith(
      lobbyStatus: ConferenceLobbyStatus.denied,
      denyReason: reason,
    );
  }

  /// Meeting over. Only honored when [byPeerId] is the host we know about
  /// (device→master collapsed) — anyone else claiming "ended" is ignored.
  Future<void> onEnded(String confId, String byPeerId) async {
    if (state.activeConfId != confId) return;
    final links = ref.read(deviceLinkProvider);
    final expectedHost = state.hostPeerId;
    if (expectedHost != null &&
        expectedHost.isNotEmpty &&
        !links.sameIdentity(byPeerId, expectedHost)) {
      debugPrint(
          '[HOLLOW-CONF] Ignoring ConferenceEnded from non-host $byPeerId');
      return;
    }
    _forgetAgreed(confId);
    await _leaveVoiceIfInConference(confId);
    try {
      await conference_api.conferenceLeave(confId: confId);
    } catch (_) {}
    _clearConfChat(confId);
    state = state.copyWith(clearActive: true);
    _toast('Meeting ended', HollowToastType.info);
  }

  /// (Host) remove a CURRENT member — Rust commits the MLS remove (their
  /// SFrame key rotates away) and sends the teardown signal.
  Future<void> kick(String peerId) async {
    final confId = state.activeConfId;
    if (confId == null || !state.isHost) return;
    try {
      await conference_api.conferenceKick(confId: confId, peerId: peerId);
    } catch (e) {
      _toast(friendlyError(e, fallback: "Couldn't remove them. Try again."),
          HollowToastType.error);
    }
  }

  /// We were removed by the host, with the same host validation as [onEnded]:
  /// a random member can't fake-kick us out of the UI.
  Future<void> onKicked(String confId, String byPeerId) async {
    if (state.activeConfId != confId || state.isHost) return;
    final links = ref.read(deviceLinkProvider);
    final expectedHost = state.hostPeerId;
    if (expectedHost != null &&
        expectedHost.isNotEmpty &&
        !links.sameIdentity(byPeerId, expectedHost)) {
      debugPrint(
          '[HOLLOW-CONF] Ignoring ConferenceKicked from non-host $byPeerId');
      return;
    }
    _forgetAgreed(confId);
    await _leaveVoiceIfInConference(confId);
    try {
      await conference_api.conferenceLeave(confId: confId);
    } catch (_) {}
    _clearConfChat(confId);
    state = state.copyWith(clearActive: true);
    _toast('You were removed from the meeting', HollowToastType.info);
  }

  Future<void> _leaveVoiceIfInConference(String confId) async {
    final vc = ref.read(voiceChannelProvider);
    if (vc.currentServerId == conferenceServerId(confId)) {
      await ref.read(voiceChannelProvider.notifier).leaveChannel();
    }
  }

  /// Own display name + avatar hash for handshakes. Light-announce rule: hashes
  /// only, never blobs; v1 sends an empty hash and receivers fall back to initials.
  (String, String) _ownProfileLight() {
    final myId = ref.read(identityProvider).peerId ?? '';
    final profile = ref.read(profileProvider)[myId];
    return (displayNameForPeer(profile, myId), '');
  }

  void _toast(String message, HollowToastType type) {
    final ctx = hollowNavigatorKey.currentContext;
    final overlay = hollowNavigatorKey.currentState?.overlay;
    if (ctx == null || overlay == null) return;
    HollowToast.show(ctx, message, type: type, overlayState: overlay);
  }
}

/// A meeting id that names its host (40 lowercase hex); older rooms had 32.
final _hostPinnedConfId = RegExp(r'^[0-9a-f]{40}$');
final _linkKeyShape = RegExp(r'^[A-Za-z0-9_-]{43}$');

final conferenceProvider =
    NotifierProvider<ConferenceNotifier, ConferenceState>(
        ConferenceNotifier.new);

/// Whether a switch to [confId] gives up another meeting [conf] holds: a knock
/// that was refused holds nothing worth asking about.
bool holdsMeetingOtherThan(ConferenceState conf, String confId) =>
    conf.meetingActive &&
    conf.activeConfId != confId &&
    conf.lobbyStatus != ConferenceLobbyStatus.denied;

/// Whether we hold the active meeting yet sit outside its call: stepped out, or
/// put out of the voice room some other way.
bool meetingOutOfSeat(ConferenceState conf, VoiceChannelState voice) {
  final confId = conf.activeConfId;
  if (confId == null) return false;
  final seated = voice.currentServerId == conferenceServerId(confId) &&
      voice.currentChannelId == kConferenceChannelId;
  return switch (conf.lobbyStatus) {
    ConferenceLobbyStatus.steppedOut => true,
    ConferenceLobbyStatus.inCall => !seated,
    _ => false,
  };
}

/// Whether the voice room we sit in is the active meeting's, whose leave has to
/// go through the meeting: a bare voice leave strands the meeting state.
bool inActiveConferenceCallOf(ProviderRead read) {
  final conf = read(conferenceProvider);
  if (!conf.meetingActive || conf.activeConfId == null) return false;
  return read(voiceChannelProvider).currentServerId == conf.activeServerId;
}
