import 'dart:io' show Platform;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/afk_room_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart'
    show showEventToast;
import 'package:hollow/src/core/providers/seat_notice_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart' show ProviderRead;
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/theme/hollow_shadows.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// One device of a person in a voice room: what a move moves (#109).
typedef VoiceSeat = ({
  String serverId,
  String channelId,
  String device,
  String master,
  String name,
});

/// Asks [seat]'s app to go to [to], and says so when nothing came of it.
Future<void> moveVoiceSeat(ProviderRead read, VoiceSeat seat, String to) async {
  String? failed;
  try {
    final moved = await read(voiceMoverProvider).move(
        serverId: seat.serverId,
        from: seat.channelId,
        to: to,
        device: seat.device);
    if (!moved) failed = "${seat.name} wasn't moved";
  } catch (e) {
    failed = friendlyError(e, fallback: "Couldn't move ${seat.name}");
  }
  if (failed == null) return;
  showEventToast(failed,
      kind: 'voice_move', id: seat.serverId, type: HollowToastType.error);
}

/// The room of [serverId] the device [device] sits in, if any.
String? voiceRoomOf(VoiceChannelState vc, String serverId, String device) {
  for (final MapEntry(:key, :value)
      in (vc.participants[serverId] ?? const {}).entries) {
    if (value.contains(device)) return key;
  }
  return null;
}

/// "Move to" with every room the move can work for; null when there is none. The node
/// answers which, so a row never offers what it would refuse.
HollowMenuItem? moveToMenuItem({
  required WidgetRef menuRef,
  required WidgetRef ref,
  required String serverId,
  required String device,
  required String master,
  required String name,
}) {
  final from = menuRef.watch(voiceChannelProvider
      .select((vc) => voiceRoomOf(vc, serverId, device)));
  if (from == null) return null;
  final rooms = menuRef
      .watch(voiceMoveRoomsProvider(
          (serverId: serverId, from: from, device: device)))
      .valueOrNull;
  final channels = menuRef.watch(serverChannelsProvider(serverId)).valueOrNull;
  if (rooms == null || rooms.isEmpty || channels == null) return null;
  final afk =
      menuRef.watch(serverAfkVoiceProvider(serverId)).valueOrNull?.channelId;
  final named = [
    for (final id in rooms)
      if (channels[id]?.name case final room?) (id, room),
  ]..sort((a, b) => a.$2.toLowerCase().compareTo(b.$2.toLowerCase()));
  if (named.isEmpty) return null;
  final seat = (
    serverId: serverId,
    channelId: from,
    device: device,
    master: master,
    name: name,
  );
  return HollowMenuItem(
    icon: LucideIcons.arrowRightLeft,
    label: 'Move to',
    submenu: [
      for (final (id, room) in named)
        HollowMenuItem(
          icon: LucideIcons.volume2,
          label: room,
          semanticLabel: 'Move $name to $room',
          trailing: id == afk ? 'AFK' : null,
          onTap: () => moveVoiceSeat(ref.read, seat, id),
        ),
    ],
  );
}

/// The person being dragged and the rooms that take them. Empty rooms = nothing lights up:
/// the node has not answered yet, or it says no.
typedef VoiceSeatDrag = ({VoiceSeat seat, Set<String> rooms});

final voiceSeatDragProvider = StateProvider<VoiceSeatDrag?>((_) => null);

/// A drag of a person starts on a computer only: on a touch screen it would take the
/// list's scroll, and the menu does the same.
bool get voiceSeatDragSupported =>
    Platform.isWindows || Platform.isMacOS || Platform.isLinux;

/// Makes a person's row in a voice room draggable onto another room.
class VoiceSeatDraggable extends ConsumerStatefulWidget {
  const VoiceSeatDraggable({super.key, required this.seat, required this.child});

  final VoiceSeat seat;
  final Widget child;

  @override
  ConsumerState<VoiceSeatDraggable> createState() => _VoiceSeatDraggableState();
}

class _VoiceSeatDraggableState extends ConsumerState<VoiceSeatDraggable> {
  late final _drag = ref.read(voiceSeatDragProvider.notifier);
  bool _dragging = false;
  ProviderSubscription<AsyncValue<Set<String>>>? _rooms;

  @override
  void initState() {
    super.initState();
    _drag;
  }

  /// A row that goes while it is dragged (the person left) never hears the drag end, and
  /// the rooms would stay lit.
  @override
  void dispose() {
    if (_dragging) Future.microtask(() => _drag.state = null);
    super.dispose();
  }

  void _start() {
    final seat = widget.seat;
    _dragging = true;
    _drag.state = (seat: seat, rooms: const {});
    _rooms = ref.listenManual(
        voiceMoveRoomsProvider((
          serverId: seat.serverId,
          from: seat.channelId,
          device: seat.device,
        )),
        (_, rooms) =>
            _drag.state = (seat: seat, rooms: rooms.valueOrNull ?? const {}),
        fireImmediately: true);
  }

  void _end() {
    _dragging = false;
    _rooms?.close();
    _rooms = null;
    _drag.state = null;
  }

  @override
  Widget build(BuildContext context) => Draggable<VoiceSeat>(
        data: widget.seat,
        dragAnchorStrategy: pointerDragAnchorStrategy,
        onDragStarted: _start,
        onDragEnd: (_) => _end(),
        feedback: _DraggedPerson(seat: widget.seat),
        child: widget.child,
      );
}

/// The person under the pointer while they are dragged.
class _DraggedPerson extends StatelessWidget {
  const _DraggedPerson({required this.seat});

  final VoiceSeat seat;

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    // The overlay it hangs in has no text style of its own.
    return DefaultTextStyle(
      style: HollowTypography.label.copyWith(color: hollow.textPrimary),
      child: Container(
        constraints: const BoxConstraints(maxWidth: 220),
        padding: const EdgeInsets.symmetric(
            horizontal: HollowSpacing.sm, vertical: HollowSpacing.xs),
        decoration: BoxDecoration(
          color: hollow.overlay,
          borderRadius: BorderRadius.circular(hollow.radiusMd),
          border: Border.all(color: hollow.border),
          boxShadow: HollowShadows.float,
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            HollowAvatar(peerId: seat.master, size: 20),
            const SizedBox(width: HollowSpacing.sm),
            Flexible(
              child: Text(
                seat.name,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// A voice room that takes a person dragged onto it. [builder] gets whether the dragged
/// person may come here and whether they are over it now.
class VoiceSeatTarget extends ConsumerWidget {
  const VoiceSeatTarget({
    super.key,
    required this.serverId,
    required this.channelId,
    required this.builder,
  });

  final String serverId;
  final String channelId;
  final Widget Function(BuildContext context, {required bool takes, required bool over})
      builder;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final takes = ref.watch(voiceSeatDragProvider.select((d) =>
        d != null &&
        d.seat.serverId == serverId &&
        d.rooms.contains(channelId)));
    return DragTarget<VoiceSeat>(
      // Asked once, as the pointer comes in, which may be before the node answered: the
      // drop decides by the answer then.
      onWillAcceptWithDetails: (_) => true,
      onAcceptWithDetails: (d) {
        final rooms = ref.read(voiceSeatDragProvider)?.rooms ?? const {};
        if (rooms.contains(channelId)) {
          moveVoiceSeat(ref.read, d.data, channelId);
        }
      },
      builder: (context, candidates, _) =>
          builder(context, takes: takes, over: takes && candidates.isNotEmpty),
    );
  }
}
