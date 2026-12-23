import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;

/// The channels one label opens: [see] lets people in, [post] only lets them
/// write in a channel they get into some other way.
class LabelChannels {
  final List<ChannelInfo> see;
  final List<ChannelInfo> post;

  const LabelChannels({this.see = const [], this.post = const []});

  /// Voice channels have no posting gate: Rust never reads one for them.
  factory LabelChannels.of(String labelId, Iterable<ChannelInfo> channels) {
    final byName = channels.toList()..sort((a, b) => a.name.compareTo(b.name));
    return LabelChannels(
      see: [
        for (final c in byName)
          if (c.visibilityLabels.contains(labelId)) c,
      ],
      post: [
        for (final c in byName)
          if (c.postingLabels.contains(labelId) &&
              !c.visibilityLabels.contains(labelId) &&
              c.channelType != ChannelType.voice)
            c,
      ],
    );
  }

  /// Without the channels a phone may not say are NSFW, [namesMarked] being
  /// `AgeGateState.namesMarked`.
  LabelChannels sayable(bool namesMarked) => namesMarked
      ? this
      : LabelChannels(
          see: [for (final c in see) if (!c.nsfw) c],
          post: [for (final c in post) if (!c.nsfw) c],
        );

  bool get isEmpty => see.isEmpty && post.isEmpty;
}

/// Whether anyone may walk through this gate: one of its labels is cosmetic, so
/// a member picks it alone, whatever its other labels are.
bool gateIsOptIn(List<String> gate, Iterable<crdt_api.LabelFfi> labels) =>
    labels.any((l) => !l.access && gate.contains(l.labelId));

/// "#a", "#a and #b", "#a, #b and #c", "#a, #b and 4 more" past [most].
String nameChannels(List<ChannelInfo> channels, {int most = 3}) =>
    joinNames([for (final c in channels) '#${c.name}'], most: most);

/// [names] as people say a list, at most [most] entries long.
String joinNames(List<String> names, {String last = 'and', int most = 3}) {
  if (names.length <= 1) return names.join();
  final all = names.length <= most;
  final lead = names.sublist(0, all ? names.length - 1 : most - 1);
  final end = all ? names.last : '${names.length - lead.length} more';
  return '${lead.join(', ')} $last $end';
}
