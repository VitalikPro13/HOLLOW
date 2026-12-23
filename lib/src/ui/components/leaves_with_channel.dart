import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';

/// Names the channel a surface with no page of its own shows (the Archive's reading
/// pane), for a route opened from it to leave with.
class ChannelSurface extends InheritedWidget {
  /// As `"serverId:channelId"`.
  final String channelKey;

  const ChannelSurface(
      {super.key, required this.channelKey, required super.child});

  static String? keyOf(BuildContext context) => context
      .getInheritedWidgetOfExactType<ChannelSurface>()
      ?.channelKey;

  @override
  bool updateShouldNotify(ChannelSurface old) => old.channelKey != channelKey;
}

/// Takes the route it sits on away once this device hides the channel, or the whole
/// server, it was opened from: the page under it leaves by its list, which a route
/// on top never hears of. Says nothing, since the page or the archive already does.
class LeavesWithChannel extends ConsumerStatefulWidget {
  final String serverId;
  final String channelId;
  final Widget child;

  const LeavesWithChannel(
      {super.key,
      required this.serverId,
      required this.channelId,
      required this.child});

  /// [child] as it is where nothing hides it: a DM, or no conversation known.
  static Widget over(String? channelKey, Widget child) {
    final at = channelKey?.indexOf(':') ?? -1;
    return at <= 0
        ? child
        : LeavesWithChannel(
            serverId: channelKey!.substring(0, at),
            channelId: channelKey.substring(at + 1),
            child: child);
  }

  @override
  ConsumerState<LeavesWithChannel> createState() => _LeavesWithChannelState();
}

class _LeavesWithChannelState extends ConsumerState<LeavesWithChannel> {
  late final _gone = channelGoneProvider(
      (serverId: widget.serverId, channelId: widget.channelId));

  @override
  void initState() {
    super.initState();
    // One hidden while its opening still waited for something.
    if (ref.read(_gone)) _leaveSoon();
  }

  void _leaveSoon() =>
      WidgetsBinding.instance.addPostFrameCallback((_) => _leave());

  void _leave() {
    if (!mounted) return;
    final route = ModalRoute.of(context);
    if (route == null || !route.isActive || route.isFirst) return;
    // By identity: another page may lie on top.
    route.navigator?.removeRoute(route);
  }

  @override
  Widget build(BuildContext context) {
    ref.listen(_gone, (_, gone) {
      if (gone) _leaveSoon();
    });
    return ChannelSurface(
        channelKey: '${widget.serverId}:${widget.channelId}',
        child: widget.child);
  }
}
