import 'dart:math' as math;

import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';

/// A row of [lead] then [extra], where [extra] is dropped whole when both do
/// not fit at their natural widths. [lead] keeps what is left and may then
/// ellipsize; [extra] is never squeezed.
///
/// For a status word beside something that must stay (a badge beside a call
/// timer). [lead] must report intrinsic widths: no LayoutBuilder inside it.
///
/// With [dropLead] the roles swap: [lead] goes whole and [extra] takes its
/// place, for a word that matters more than what it follows (a link in
/// trouble beside the timer). [lead] stays while [extra]'s MINIMUM intrinsic
/// width fits beside it, and [extra] gets at most the width left, so one that
/// can shorten itself must (a `FirstThatFits` dropping an icon, an ellipsis).
class DropWhenTight extends MultiChildRenderObjectWidget {
  /// The space between [lead] and [extra] when both show.
  final double gap;

  final bool dropLead;

  DropWhenTight({
    super.key,
    required Widget lead,
    required Widget extra,
    required this.gap,
    this.dropLead = false,
  }) : super(children: [lead, extra]);

  @override
  RenderDropWhenTight createRenderObject(BuildContext context) =>
      RenderDropWhenTight(gap: gap, dropLead: dropLead);

  @override
  void updateRenderObject(
      BuildContext context, RenderDropWhenTight renderObject) {
    renderObject
      ..gap = gap
      ..dropLead = dropLead;
  }
}

class _DropParentData extends ContainerBoxParentData<RenderBox> {}

class RenderDropWhenTight extends RenderBox
    with
        ContainerRenderObjectMixin<RenderBox, _DropParentData>,
        RenderBoxContainerDefaultsMixin<RenderBox, _DropParentData> {
  RenderDropWhenTight({required double gap, bool dropLead = false})
      : _gap = gap,
        _dropLead = dropLead;

  double _gap;
  set gap(double value) {
    if (value == _gap) return;
    _gap = value;
    markNeedsLayout();
  }

  bool _dropLead;
  set dropLead(bool value) {
    if (value == _dropLead) return;
    _dropLead = value;
    markNeedsLayout();
  }

  /// Whether the extra child showed at the last layout.
  bool get showsExtra => _showsExtra;
  bool _showsExtra = false;

  /// Whether the lead child showed at the last layout.
  bool get showsLead => _showsLead;
  bool _showsLead = true;

  RenderBox get _lead => firstChild!;
  RenderBox get _extra => lastChild!;

  @override
  void setupParentData(RenderBox child) {
    if (child.parentData is! _DropParentData) {
      child.parentData = _DropParentData();
    }
  }

  @override
  double computeMinIntrinsicWidth(double height) => _dropLead
      ? _extra.getMinIntrinsicWidth(height)
      : _lead.getMinIntrinsicWidth(height);

  @override
  double computeMaxIntrinsicWidth(double height) {
    final extra = _extra.getMaxIntrinsicWidth(height);
    return _lead.getMaxIntrinsicWidth(height) + (extra > 0 ? _gap + extra : 0);
  }

  @override
  double computeMinIntrinsicHeight(double width) => math.max(
      _lead.getMinIntrinsicHeight(width), _extra.getMinIntrinsicHeight(width));

  @override
  double computeMaxIntrinsicHeight(double width) => math.max(
      _lead.getMaxIntrinsicHeight(width), _extra.getMaxIntrinsicHeight(width));

  @override
  Size computeDryLayout(BoxConstraints constraints) =>
      _layout(constraints, dry: true);

  @override
  void performLayout() {
    size = _layout(constraints, dry: false);
  }

  Size _layout(BoxConstraints constraints, {required bool dry}) {
    final height = constraints.maxHeight;
    final room = constraints.maxWidth;
    final leadNatural = _lead.getMaxIntrinsicWidth(height);
    var loose = BoxConstraints(maxHeight: height);
    if (_dropLead) {
      final extraMin = _extra.getMinIntrinsicWidth(height);
      final beside = extraMin > 0 && leadNatural + _gap + extraMin <= room;
      loose = BoxConstraints(
          maxWidth: beside ? room - leadNatural - _gap : room,
          maxHeight: height);
      if (extraMin > 0 && !beside) {
        final extraSize = dry
            ? _extra.getDryLayout(loose)
            : (_extra..layout(loose, parentUsesSize: true)).size;
        // The lead still lays out, so it can be read back; it is never painted.
        final out = constraints.constrain(extraSize);
        if (!dry) {
          _lead.layout(BoxConstraints(maxWidth: room, maxHeight: height));
          _showsExtra = true;
          _showsLead = false;
          (_extra.parentData! as _DropParentData).offset =
              Offset(0, (out.height - extraSize.height) / 2);
        }
        return out;
      }
    }
    final extraSize = dry
        ? _extra.getDryLayout(loose)
        : (_extra..layout(loose, parentUsesSize: true)).size;
    final extraWidth = extraSize.width > 0 ? _gap + extraSize.width : 0.0;
    final shows = extraWidth > 0 && leadNatural + extraWidth <= room;

    final leadConstraints = BoxConstraints(
        maxWidth: shows ? room - extraWidth : room, maxHeight: height);
    final leadSize = dry
        ? _lead.getDryLayout(leadConstraints)
        : (_lead..layout(leadConstraints, parentUsesSize: true)).size;
    final rowHeight =
        shows ? math.max(leadSize.height, extraSize.height) : leadSize.height;
    final out = constraints.constrain(Size(
        leadSize.width + (shows ? extraWidth : 0), rowHeight));
    if (dry) return out;

    _showsExtra = shows;
    _showsLead = true;
    (_lead.parentData! as _DropParentData).offset =
        Offset(0, (out.height - leadSize.height) / 2);
    (_extra.parentData! as _DropParentData).offset = Offset(
        leadSize.width + _gap, (out.height - extraSize.height) / 2);
    return out;
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    if (_showsLead) {
      context.paintChild(
          _lead, offset + (_lead.parentData! as _DropParentData).offset);
    }
    if (_showsExtra) {
      context.paintChild(
          _extra, offset + (_extra.parentData! as _DropParentData).offset);
    }
  }

  @override
  bool hitTestChildren(BoxHitTestResult result, {required Offset position}) {
    for (final child in [if (_showsExtra) _extra, if (_showsLead) _lead]) {
      final at = (child.parentData! as _DropParentData).offset;
      final hit = result.addWithPaintOffset(
        offset: at,
        position: position,
        hitTest: (result, transformed) =>
            child.hitTest(result, position: transformed),
      );
      if (hit) return true;
    }
    return false;
  }

  @override
  void visitChildrenForSemantics(RenderObjectVisitor visitor) {
    if (_showsLead) visitor(_lead);
    if (_showsExtra) visitor(_extra);
  }
}
