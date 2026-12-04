import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/emote_image.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';

/// A reaction's glyph box at text scale 1, for a custom emote and a Unicode
/// emoji alike, so their chips stand one height (32 px, the desktop control
/// height). Emotes are stored at 64 px: sharp while pixel ratio times text
/// scale stays under about 2.9, upscaled past it like inline emotes.
const double kReactionGlyphSize = 22;

/// The emoji's size inside that box: Apple draws a 20 px glyph at 20, Noto
/// (Linux, Android) a little larger, both as tall as an emote by eye.
const double _emojiSize = 20;

/// Reactions below a message, one chip each, sorted by count and then by
/// earliest addition. Yours is the selected chip. A blocked person's
/// reactions are neither shown nor counted.
class ReactionBar extends ConsumerWidget {
  /// Emoji to the peer ids that reacted with it.
  final Map<String, List<String>> reactions;

  /// Highlights this peer's own reactions.
  final String localPeerId;

  /// Null in read-only mode, where the chips render but do not take taps.
  final void Function(String emoji)? onToggleReaction;

  const ReactionBar({
    super.key,
    required this.reactions,
    required this.localPeerId,
    this.onToggleReaction,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final blocked = ref.watch(blockedUsersProvider);
    final links = ref.watch(deviceLinkProvider);
    final shown = blocked.isEmpty
        ? reactions
        : {
            for (final e in reactions.entries)
              if (e.value
                      .where((id) => !blocked.contains(links.identityOf(id)))
                      .toList()
                  case final kept when kept.isNotEmpty)
                e.key: kept,
          };
    if (shown.isEmpty) return const SizedBox.shrink();

    // Insertion order breaks ties, so equal counts stay chronological.
    final sorted = shown.entries.toList()
      ..sort((a, b) => b.value.length.compareTo(a.value.length));

    // On a phone each chip's box is a 44 px target around the painted chip; the
    // spacing gives that margin back, so the painted gaps stay. A row's target
    // may reach into the gap above it but never over the chip painted there,
    // which is why that gap is at least the margin.
    final scaler = MediaQuery.textScalerOf(context);
    final label = HollowTypography.label;
    final painted = HollowChip.paintedHeight(math.max(scaler.scale(kReactionGlyphSize),
        scaler.scale(label.fontSize!) * label.height!));
    final margin = HollowChip.onTouchPlatform
        ? math.max(0.0, (HollowChip.touchSize - painted) / 2)
        : 0.0;
    final gap = math.max(HollowSpacing.xs, margin);
    final above = math.max(0.0, HollowSpacing.xs - margin);

    return Padding(
      padding: EdgeInsets.only(top: above),
      child: Wrap(
        spacing: HollowSpacing.xs,
        runSpacing: gap - 2 * margin,
        children: [
          for (final entry in sorted)
            _reaction(context, entry.key, entry.value),
        ],
      ),
    );
  }

  Widget _reaction(BuildContext context, String emoji, List<String> reactors) {
    final emote = parseEmoteToken(emoji);
    // The count beside it grows with the text scale, so the glyph does too.
    final glyph = MediaQuery.textScalerOf(context).scale(kReactionGlyphSize);
    final toggle = onToggleReaction;
    final icon = emote != null
        ? EmoteImage(
            name: emote.name,
            hash: emote.hash,
            size: glyph,
            fallbackStyle: HollowTypography.caption,
          )
        : SizedBox(
            height: glyph,
            child: Center(
              widthFactor: 1,
              child: Text(
                emoji,
                style: HollowTypography.body.copyWith(fontSize: _emojiSize), // design-ignore: emoji glyph at its cell size
              ),
            ),
          );
    // Nothing to toggle (a peeked, read-only row): a badge, never a chip that
    // looks pressable.
    if (toggle == null) {
      return Semantics(
        label: 'Reaction ${emote != null ? ':${emote.name}:' : emoji}, ${reactors.length}',
        excludeSemantics: true,
        child: HollowBadge('${reactors.length}', leading: icon),
      );
    }
    return HollowChip(
      label: '${reactors.length}',
      selected: reactors.contains(localPeerId),
      touchTarget: true,
      onTap: () => toggle(emoji),
      semanticLabel:
          'Reaction ${emote != null ? ':${emote.name}:' : emoji}, ${reactors.length}',
      leading: icon,
    );
  }
}
