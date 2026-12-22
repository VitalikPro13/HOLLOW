import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/components/hover_scope.dart';
import 'package:hollow/src/ui/components/overlay_anchor.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The "i" beside a setting whose one visible line cannot hold everything
/// worth knowing (design language 4.3): a click or tap opens the details, a
/// popover under the row on a computer, a bottom sheet on a phone.
///
/// Never a tooltip and never a long press: a tooltip holds a label only, and a
/// long press is a gesture nobody finds.
class HollowInfoButton extends StatefulWidget {
  /// The setting's name: the sheet's title and the screen reader's
  /// "About" followed by it.
  final String setting;

  /// The details, plain prose.
  final String details;

  /// Phone sizing (a 48 px target, a sheet) instead of the pointer's.
  final bool touch;

  /// The popover opens leftwards from the trailing edge of the button.
  final bool alignEnd;

  const HollowInfoButton({
    super.key,
    required this.setting,
    required this.details,
    this.touch = false,
    this.alignEnd = false,
  });

  /// The square a pointer hits, painted on hover: design language 5.3's
  /// desktop floor.
  static const double size = 28;

  /// A finger's target; the lit square inside it is [_touchFill].
  static const double touchTarget = 48;

  @override
  State<HollowInfoButton> createState() => _HollowInfoButtonState();
}

const double _touchFill = 32;

/// The popover's widest: about 50 characters a line at body size.
const double _kPopoverWidth = 320;

class _HollowInfoButtonState extends State<HollowInfoButton> {
  /// Lit while its popover or sheet is up, so the eye finds where it came from.
  bool _open = false;

  Future<void> _show() async {
    setState(() => _open = true);
    await showHollowInfo(
      context,
      setting: widget.setting,
      details: widget.details,
      touch: widget.touch,
      alignEnd: widget.alignEnd,
    );
    if (mounted) setState(() => _open = false);
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final side = widget.touch ? _touchFill : HollowInfoButton.size;
    final radius = BorderRadius.circular(hollow.radiusMd);
    Widget button = HollowPressable(
      onTap: _show,
      semanticLabel: 'About ${widget.setting}',
      borderRadius: radius,
      backgroundColor: _open ? hollow.elevated : null,
      child: SizedBox.square(
        dimension: side,
        child: _Glyph(lit: _open),
      ),
    );
    if (!widget.touch) {
      // A label only; the details are one click away.
      return HollowTooltip(message: 'Details', child: button);
    }
    return SizedBox.square(
      dimension: HollowInfoButton.touchTarget,
      child: Center(child: button),
    );
  }
}

class _Glyph extends StatelessWidget {
  final bool lit;
  const _Glyph({required this.lit});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final hovered = HoverScope.maybeOf(context) ?? false;
    return Icon(
      LucideIcons.info,
      size: 16,
      color: lit || hovered ? hollow.textPrimary : hollow.textTertiary,
    );
  }
}

/// The rows an "i" explains mark themselves so its popover opens under the
/// whole row, keeping the setting's name and its visible line readable.
class HollowInfoAnchor extends StatelessWidget {
  final Widget child;
  const HollowInfoAnchor({super.key, required this.child});

  @override
  Widget build(BuildContext context) => child;
}

/// Opens [details] for [setting]: a sheet with the setting named on top when
/// [touch], else a popover under the nearest [HollowInfoAnchor] (or under
/// [context] itself), its leading edge on [context]. Completes when it closes.
Future<void> showHollowInfo(
  BuildContext context, {
  required String setting,
  required String details,
  bool touch = false,
  bool alignEnd = false,
}) {
  if (touch) {
    return showHollowSheet<void>(
      context: context,
      builder: (_) => _InfoSheet(setting: setting, details: details),
    );
  }
  final box = context.findRenderObject() as RenderBox?;
  final size = box?.size ?? Size.zero;
  final mark = overlayAnchorOf(
    context,
    localOffset: Offset(alignEnd ? size.width : 0, 0),
  );
  var top = mark.dy + size.height + HollowSpacing.xs;
  var above = mark.dy - HollowSpacing.xs;
  context.visitAncestorElements((e) {
    if (e.widget is! HollowInfoAnchor) return true;
    final row = e.findRenderObject() as RenderBox?;
    if (row != null && row.hasSize) {
      final rowTop = overlayAnchorOf(e).dy;
      top = rowTop + row.size.height - HollowSpacing.xs;
      above = rowTop + HollowSpacing.xs;
    }
    return false;
  });
  // Near the window's end the popover slides left to fit, rather than
  // flipping to the far side of the "i".
  var x = mark.dx;
  final overlay = Overlay.maybeOf(context)?.context.findRenderObject();
  if (!alignEnd && overlay is RenderBox && overlay.hasSize) {
    x = math.min(x, overlay.size.width - _kPopoverWidth - HollowSpacing.sm);
  }
  return showHollowMenu(
    context: context,
    alignEnd: alignEnd,
    anchor: Offset(x, top),
    aboveY: above,
    barrierLabel: 'Close details',
    minWidth: 240,
    maxWidth: _kPopoverWidth,
    builder: (_, _) => [HollowMenuCustom(_InfoPopoverText(details))],
  );
}

/// The popover's words, no title: the "i" sits on the setting's name, so a
/// title would say it twice.
class _InfoPopoverText extends StatelessWidget {
  final String details;
  const _InfoPopoverText(this.details);

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Padding(
      padding: const EdgeInsets.all(HollowSpacing.sm),
      child: Text(
        details,
        style: HollowTypography.body.copyWith(color: hollow.textSecondary),
      ),
    );
  }
}

class _InfoSheet extends StatelessWidget {
  final String setting;
  final String details;
  const _InfoSheet({required this.setting, required this.details});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return SafeArea(
      top: false,
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(
          HollowSpacing.lg,
          HollowSpacing.sm,
          HollowSpacing.lg,
          HollowSpacing.xl,
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Semantics(
              header: true,
              child: Text(
                setting,
                style: HollowTypography.subheading.copyWith(
                  color: hollow.textPrimary,
                ),
              ),
            ),
            const SizedBox(height: HollowSpacing.sm),
            Text(
              details,
              style: HollowTypography.bodyTouch.copyWith(
                color: hollow.textSecondary,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// The two parts of a [HollowTitleWithInfo].
enum HollowTitleSlot { text, mark }

/// A name with its "i" right after the last word, wrapping with it. The name
/// stays one plain [Text], so it reads and finds like any other title.
class HollowTitleWithInfo
    extends SlottedMultiChildRenderObjectWidget<HollowTitleSlot, RenderBox> {
  final String title;
  final TextStyle style;
  final Widget mark;

  const HollowTitleWithInfo({
    super.key,
    required this.title,
    required this.style,
    required this.mark,
  });

  @override
  Iterable<HollowTitleSlot> get slots => HollowTitleSlot.values;

  @override
  Widget? childForSlot(HollowTitleSlot slot) => switch (slot) {
        HollowTitleSlot.text => Text(title, style: style),
        HollowTitleSlot.mark => mark,
      };

  @override
  RenderHollowTitleWithInfo createRenderObject(BuildContext context) =>
      RenderHollowTitleWithInfo(
        title: title,
        style: style,
        scaler: MediaQuery.textScalerOf(context),
        direction: Directionality.of(context),
      );

  @override
  void updateRenderObject(
      BuildContext context, RenderHollowTitleWithInfo renderObject) {
    renderObject.update(
      title: title,
      style: style,
      scaler: MediaQuery.textScalerOf(context),
      direction: Directionality.of(context),
    );
  }
}

class RenderHollowTitleWithInfo extends RenderBox
    with SlottedContainerRenderObjectMixin<HollowTitleSlot, RenderBox> {
  RenderHollowTitleWithInfo({
    required String title,
    required TextStyle style,
    required TextScaler scaler,
    required TextDirection direction,
  })  : _title = title,
        _style = style,
        _scaler = scaler,
        _direction = direction;

  static const double _gap = HollowSpacing.xs;

  String _title;
  TextStyle _style;
  TextScaler _scaler;
  TextDirection _direction;

  void update({
    required String title,
    required TextStyle style,
    required TextScaler scaler,
    required TextDirection direction,
  }) {
    if (title == _title &&
        style == _style &&
        scaler == _scaler &&
        direction == _direction) {
      return;
    }
    _title = title;
    _style = style;
    _scaler = scaler;
    _direction = direction;
    markNeedsLayout();
  }

  RenderBox get _text => childForSlot(HollowTitleSlot.text)!;
  RenderBox get _mark => childForSlot(HollowTitleSlot.mark)!;

  Size get _markSize => _mark.getDryLayout(const BoxConstraints());

  /// The last line's end and middle when the name is wrapped at [width].
  ({double end, double middle}) _lastLine(double width) {
    final painter = TextPainter(
      text: TextSpan(text: _title, style: _style),
      textDirection: _direction,
      textScaler: _scaler,
    )..layout(maxWidth: width);
    final lines = painter.computeLineMetrics();
    painter.dispose();
    if (lines.isEmpty) return (end: 0, middle: 0);
    final last = lines.last;
    final top = last.baseline - last.ascent;
    return (end: last.left + last.width, middle: top + last.height / 2);
  }

  @override
  double computeMinIntrinsicWidth(double height) =>
      math.max(_text.getMinIntrinsicWidth(height), _markSize.width);

  @override
  double computeMaxIntrinsicWidth(double height) =>
      _text.getMaxIntrinsicWidth(height) + _gap + _markSize.width;

  @override
  double computeMinIntrinsicHeight(double width) =>
      _layout(BoxConstraints(maxWidth: width), dry: true).height;

  @override
  double computeMaxIntrinsicHeight(double width) =>
      _layout(BoxConstraints(maxWidth: width), dry: true).height;

  @override
  Size computeDryLayout(covariant BoxConstraints constraints) =>
      _layout(constraints, dry: true);

  @override
  void performLayout() {
    size = _layout(constraints, dry: false);
  }

  Size _layout(BoxConstraints constraints, {required bool dry}) {
    final mark = _markSize;
    final room = _gap + mark.width;
    var width = constraints.hasBoundedWidth
        ? constraints.maxWidth
        : computeMaxIntrinsicWidth(double.infinity);
    var line = _lastLine(width);
    // No room after the last word: wrap the name a little narrower so the
    // "i" still follows a word instead of sitting alone under it.
    if (line.end + room > width) {
      width = math.max(0, width - room);
      line = _lastLine(width);
    }
    final textBox = BoxConstraints(maxWidth: width);
    final Size text;
    if (dry) {
      text = _text.getDryLayout(textBox);
    } else {
      _text.layout(textBox, parentUsesSize: true);
      _mark.layout(const BoxConstraints(), parentUsesSize: true);
      text = _text.size;
    }
    final markTop = line.middle - mark.height / 2;
    final lift = math.min(0.0, markTop);
    final textY = -lift;
    final markY = markTop - lift;
    final ltr = _direction == TextDirection.ltr;
    final w = math.max(text.width, line.end + room);
    if (!dry) {
      (_text.parentData! as BoxParentData).offset =
          Offset(ltr ? 0 : w - text.width, textY);
      (_mark.parentData! as BoxParentData).offset = Offset(
          ltr ? line.end + _gap : w - line.end - room, markY);
    }
    return constraints.constrain(
        Size(w, math.max(textY + text.height, markY + mark.height)));
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    for (final child in [_text, _mark]) {
      context.paintChild(
          child, (child.parentData! as BoxParentData).offset + offset);
    }
  }

  @override
  bool hitTestChildren(BoxHitTestResult result, {required Offset position}) {
    for (final child in [_mark, _text]) {
      final hit = result.addWithPaintOffset(
        offset: (child.parentData! as BoxParentData).offset,
        position: position,
        hitTest: (result, transformed) =>
            child.hitTest(result, position: transformed),
      );
      if (hit) return true;
    }
    return false;
  }
}
