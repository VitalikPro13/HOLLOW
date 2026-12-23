import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/archive_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart'
    show showEventToast;
import 'package:hollow/src/core/providers/mention_preview_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart' show ProviderRead;
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';

/// What a page says as the channel under it goes.
String channelMarkedText(String name) =>
    '#$name was marked NSFW and is hidden now.';
const kChannelHiddenText = 'This channel is hidden on this device.';

/// Says a thing once however many surfaces see the channel go: its page, the Archive
/// and the room hear of one mark each by its own way, up to a second apart.
class HiddenChannelSayer {
  static const _again = Duration(seconds: 5);
  String? _text;
  DateTime? _at;

  void say(String text) {
    final now = DateTime.now();
    final at = _at;
    if (text == _text && at != null && now.difference(at) < _again) return;
    _text = text;
    _at = now;
    showEventToast(text, kind: 'channel_hidden');
  }
}

final hiddenChannelSayerProvider =
    Provider<HiddenChannelSayer>((ref) => HiddenChannelSayer());

/// Says why the channel on screen goes, when it goes for being NSFW. [before] is its
/// entry in the list it left, [now] what the server says of it.
void sayChannelHidden(ProviderRead read,
    {required ChannelInfo? before, required ChannelInfo? now}) {
  if (before == null || now == null || !now.hasAccess || !now.nsfw) return;
  final sayer = read(hiddenChannelSayerProvider);
  if (!read(ageGateProvider).allowedHere) {
    sayer.say(kChannelHiddenText);
  } else if (!before.nsfw) {
    // One already marked goes by the person's own switch or their leaving the
    // room, which they know.
    sayer.say(channelMarkedText(now.name));
  }
}

/// Keeps whatever is no channel list in step with what this device hides as NSFW
/// (#137): counts, mention previews, banners, the room we sit in, the lists' own
/// data. The lists themselves read [AgeGateState.showsChannel], and an open page
/// leaves by its list ([sayChannelHidden]).
final hiddenChannelsEffectsProvider = Provider<void>((ref) {
  ref.listen<AgeGateState>(ageGateProvider, (was, now) {
    if (was == null) return;
    final switched = was.showNsfwChannels != now.showNsfwChannels ||
        was.allowedHere != now.allowedHere;
    if (was.marksUnread && !now.marksUnread) {
      // Nothing counted while no channel could be judged.
      unawaited(_recountAll(ref));
    }
    if (!identical(was.hidden, now.hidden) ||
        !identical(was.hiddenChannels, now.hiddenChannels)) {
      unawaited(_closeArchive(ref, now, switched: switched));
    }
    if (!switched && identical(was.hiddenChannels, now.hiddenChannels)) return;
    _apply(ref, was, now);
  });
});

(String, String) _split(String key) {
  final at = key.indexOf(':');
  return (key.substring(0, at), key.substring(at + 1));
}

/// Leaves the conversation the Archive has open once its channel, or its server, is
/// hidden here. On a phone its page goes by itself (`LeavesWithChannel`).
Future<void> _closeArchive(Ref ref, AgeGateState now,
    {required bool switched}) async {
  final open = ref.read(archiveSelectedChannelProvider);
  if (open == null) return;
  final (server, channel) = _split(open);
  final marked = now.hiddenChannels.contains(open);
  if (!marked && !now.hidden.contains(server)) return;
  selectArchiveConversation(ref.read);
  if (!marked) return;
  final sayer = ref.read(hiddenChannelSayerProvider);
  if (!now.allowedHere) return sayer.say(kChannelHiddenText);
  if (switched) return;
  try {
    final name = (await ChannelListNotifier.fetchChannels(server))[channel]?.name;
    if (name != null) sayer.say(channelMarkedText(name));
  } catch (_) {
    // It is gone either way.
  }
}

void _apply(Ref ref, AgeGateState was, AgeGateState now) {
  final hidden = now.hiddenChannels.difference(was.hiddenChannels);
  final shown = was.hiddenChannels.difference(now.hiddenChannels);

  ref.read(unreadProvider.notifier).dropChannels(hidden);
  ref.read(mentionPreviewProvider.notifier).dropChannels(hidden);
  for (final key in hidden) {
    final (server, channel) = _split(key);
    ref
        .read(systemNotificationProvider.notifier)
        .withdrawChannel(server, channel)
        .catchError((_) {});
  }

  final voice = ref.read(voiceChannelProvider);
  final room = !voice.isInVoiceChannel || voice.currentChannelId == null
      ? null
      : '${voice.currentServerId}:${voice.currentChannelId}';
  // A computer or an open phone stays: everyone starts with the switch off, so
  // marking a busy room would empty it. A closed phone leaves at once.
  if (room != null &&
      !now.allowedHere &&
      now.hiddenChannels.contains(room)) {
    ref.read(hiddenChannelSayerProvider).say(kChannelHiddenText);
    ref.read(voiceChannelProvider.notifier).leaveChannel().catchError((_) {});
  }
  // The channel lists hold Rust's answer from before the move.
  final selected = ref.read(selectedServerProvider);
  if (selected != null) {
    ref.read(channelListProvider.notifier).loadForServer(selected);
  }
  ref.invalidate(serverChannelsProvider);
  if (shown.isNotEmpty) unawaited(_recount(ref, shown));
}

Future<void> _recountAll(Ref ref) async {
  for (final server in ref.read(serverListProvider).keys.toList()) {
    try {
      final held = await ChannelListNotifier.fetchChannels(server);
      await ref.read(unreadProvider.notifier).recomputeServerUnread(server, [
        for (final c in held.values)
          if (c.hasAccess) c.channelId,
      ]);
    } catch (_) {
      // The next sync or start counts it.
    }
  }
}

/// Counts what came in while [shown] were hidden, from where the person last read.
/// The lists are read afresh: a channel also leaves the hidden set by being
/// deleted, or with its server.
Future<void> _recount(Ref ref, Set<String> shown) async {
  final byServer = <String, Set<String>>{};
  for (final key in shown) {
    final (server, channel) = _split(key);
    (byServer[server] ??= {}).add(channel);
  }
  for (final MapEntry(key: server, value: channels) in byServer.entries) {
    if (!ref.read(serverListProvider).containsKey(server)) continue;
    try {
      final held = await ChannelListNotifier.fetchChannels(server);
      await ref.read(unreadProvider.notifier).recomputeServerUnread(server, [
        for (final c in channels)
          if (held[c]?.hasAccess ?? false) c,
      ]);
    } catch (_) {
      // The next sync or start counts it.
    }
  }
}
