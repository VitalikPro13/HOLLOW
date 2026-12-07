import 'package:flutter/widgets.dart';
import 'package:hollow/src/theme/hollow_typography.dart';

/// One Unicode emoji at [size], its picture centred on the box it is laid
/// out in (#183).
///
/// The text is ONE line exactly [size] tall, evenly led, so it never needs
/// more room than a glyph box of that size: a taller line in a smaller box
/// was clipped by the paragraph, and Segoe UI Emoji lost the bottom of every
/// reaction. [kEmojiInkLift] then moves each platform's emoji face so its
/// picture, not its line box, sits in the middle. The picture may overhang
/// the line box a little (the faces draw it about 1.1 em tall); nothing here
/// clips it.
class EmojiGlyph extends StatelessWidget {
  final String emoji;

  /// Font size before the text scale, which [Text] applies on top.
  final double size;

  /// For an overlay that does not inherit the app's emoji fonts.
  final List<String>? fontFamilyFallback;

  const EmojiGlyph(
    this.emoji, {
    super.key,
    required this.size,
    this.fontFamilyFallback,
  });

  @override
  Widget build(BuildContext context) {
    var style = HollowTypography.body.copyWith(
      fontSize: size, // design-ignore: emoji glyph at its cell size
      height: 1,
      leadingDistribution: TextLeadingDistribution.even,
    );
    final fallback = fontFamilyFallback;
    if (fallback != null) style = style.copyWith(fontFamilyFallback: fallback);
    return FractionalTranslation(
      translation: Offset(0, -kEmojiInkLift),
      child: Text(
        emoji,
        maxLines: 1,
        softWrap: false,
        overflow: TextOverflow.visible,
        textHeightBehavior: const TextHeightBehavior(
          leadingDistribution: TextLeadingDistribution.even,
        ),
        style: style,
      ),
    );
  }
}
