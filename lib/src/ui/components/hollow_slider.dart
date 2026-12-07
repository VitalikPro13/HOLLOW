import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';

/// The one slider: volume, scale, cache caps, seek bars.
///
/// One geometry everywhere (3 px track, 6 px thumb), the accent for the filled
/// part because dragging it is the interaction, and no tick marks: a 50-step
/// cache slider drew a comb. A [label] shows while dragging, on the overlay
/// surface like a tooltip.
///
/// With a [meter] the track becomes a live level bar and the thumb a line on
/// it (the input threshold, #160): the level fills from the start, and the
/// part past the thumb shows in the success colour, so what clears the line
/// reads at a glance. No accent fill then: the value is a line, not an amount.
class HollowSlider extends StatelessWidget {
  final double value;
  final ValueChanged<double>? onChanged;
  final ValueChanged<double>? onChangeStart;
  final ValueChanged<double>? onChangeEnd;
  final double min;
  final double max;
  final int? divisions;
  final String? label;
  final SemanticFormatterCallback? semanticFormatterCallback;

  /// Over video or a dark scrim: the unfilled track is a translucent white
  /// that reads on any frame, independent of the theme.
  final bool onMedia;

  /// Draws the press halo. Off where the slider's box is tight enough that a
  /// halo would be clipped (a vertical volume popover).
  final bool halo;

  /// The filled track and thumb. Only for a slider whose value IS a colour
  /// the user picked (the annotation pen); everything else keeps the accent.
  final Color? activeColor;

  /// A live level, 0 to 1 along the track, drawn as the track itself.
  final ValueListenable<double>? meter;

  const HollowSlider({
    super.key,
    required this.value,
    required this.onChanged,
    this.onChangeStart,
    this.onChangeEnd,
    this.min = 0,
    this.max = 1,
    this.divisions,
    this.label,
    this.semanticFormatterCallback,
    this.onMedia = false,
    this.halo = true,
    this.activeColor,
    this.meter,
  });

  static const double trackHeight = 3;

  /// A [meter] track: thick enough to read as a bar under the thumb.
  static const double meterHeight = 6;
  static const double thumbRadius = 6;
  static const double haloRadius = 12;
  static const double touchTarget = 48;

  @override
  Widget build(BuildContext context) {
    final meter = this.meter;
    if (meter == null) return _build(context, null);
    return ValueListenableBuilder<double>(
      valueListenable: meter,
      builder: (context, level, _) => _build(context, level),
    );
  }

  Widget _build(BuildContext context, double? level) {
    final hollow = HollowTheme.of(context);
    final active = activeColor ?? hollow.accent;
    final inactive = onMedia
        ? const Color(0x3DFFFFFF) // design-ignore: over video, not a theme surface
        : hollow.border;

    final slider = SliderTheme(
      data: SliderThemeData(
        trackHeight: level == null ? trackHeight : meterHeight,
        trackShape: level == null
            ? const RoundedRectSliderTrackShape()
            : _MeterTrackShape(
                level: level.clamp(0.0, 1.0).toDouble(),
                base: inactive,
                below: hollow.textTertiary,
                above: hollow.success,
              ),
        activeTrackColor: active,
        inactiveTrackColor: inactive,
        disabledActiveTrackColor: hollow.textTertiary,
        disabledInactiveTrackColor: inactive,
        thumbColor: active,
        disabledThumbColor: hollow.textTertiary,
        thumbShape: const RoundSliderThumbShape(
          enabledThumbRadius: thumbRadius,
          disabledThumbRadius: thumbRadius,
          elevation: 0,
          pressedElevation: 0,
        ),
        overlayColor: halo ? active.withValues(alpha: 0.12) : Colors.transparent,
        overlayShape: halo
            ? const RoundSliderOverlayShape(overlayRadius: haloRadius)
            : SliderComponentShape.noOverlay,
        tickMarkShape: SliderTickMarkShape.noTickMark,
        showValueIndicator: ShowValueIndicator.onDrag,
        valueIndicatorShape: const RectangularSliderValueIndicatorShape(),
        valueIndicatorColor: hollow.overlay,
        valueIndicatorTextStyle:
            HollowTypography.label.copyWith(color: hollow.textPrimary),
      ),
      child: Slider(
        value: value.clamp(min, max),
        min: min,
        max: max,
        divisions: divisions,
        label: label,
        semanticFormatterCallback: semanticFormatterCallback,
        onChangeStart: onChangeStart,
        onChanged: onChanged,
        onChangeEnd: onChangeEnd,
      ),
    );

    // A finger needs 48 px; the track stays thin and centres in the taller
    // box. A fixed height, not a minimum: the render slider ignores a minimum
    // when its height is unbounded, and asserts.
    if (!_isTouch) return slider;
    return SizedBox(height: touchTarget, child: slider);
  }

  static bool get _isTouch =>
      defaultTargetPlatform == TargetPlatform.android ||
      defaultTargetPlatform == TargetPlatform.iOS;
}

/// The [HollowSlider.meter] track: the level as a bar, the stretch past the
/// thumb in the [above] colour.
class _MeterTrackShape extends SliderTrackShape with BaseSliderTrackShape {
  final double level;
  final Color base;
  final Color below;
  final Color above;

  const _MeterTrackShape({
    required this.level,
    required this.base,
    required this.below,
    required this.above,
  });

  @override
  void paint(
    PaintingContext context,
    Offset offset, {
    required RenderBox parentBox,
    required SliderThemeData sliderTheme,
    required Animation<double> enableAnimation,
    required Offset thumbCenter,
    Offset? secondaryOffset,
    bool isEnabled = false,
    bool isDiscrete = false,
    required TextDirection textDirection,
  }) {
    final track = getPreferredRect(
      parentBox: parentBox,
      offset: offset,
      sliderTheme: sliderTheme,
      isEnabled: isEnabled,
      isDiscrete: isDiscrete,
    );
    final radius = Radius.circular(track.height / 2);
    final canvas = context.canvas;
    canvas.drawRRect(
        RRect.fromRectAndRadius(track, radius), Paint()..color = base);
    if (level <= 0) return;
    final rtl = textDirection == TextDirection.rtl;
    final reach = track.width * level;
    final filled = rtl
        ? Rect.fromLTRB(track.right - reach, track.top, track.right, track.bottom)
        : Rect.fromLTRB(track.left, track.top, track.left + reach, track.bottom);
    canvas.drawRRect(
        RRect.fromRectAndRadius(filled, radius), Paint()..color = below);
    final past = rtl
        ? Rect.fromLTRB(filled.left, track.top,
            thumbCenter.dx.clamp(filled.left, filled.right), track.bottom)
        : Rect.fromLTRB(thumbCenter.dx.clamp(filled.left, filled.right),
            track.top, filled.right, track.bottom);
    if (past.width > 0) {
      canvas.drawRRect(
          RRect.fromRectAndRadius(past, radius), Paint()..color = above);
    }
  }
}
