import 'dart:math' as math;

import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';

/// The first of [children] whose natural width fits; when none does, the last
/// one at whatever width there is (it must shorten itself, an ellipsis).
///
/// For a status that sheds detail on a narrow row instead of scaling down: a
/// badge with its icon, then the same badge without it. Only the chosen child
/// is laid out, painted, hit and read aloud. Its minimum intrinsic width is
/// the last child's natural width, so a parent can ask whether the plainest
/// form still fits whole.
class FirstThatFits extends MultiChildRenderObjectWidget {
  const FirstThatFits({super.key, required super.children});

  @override
  RenderFirstThatFits createRenderObject(BuildContext context) {
    assert(children.isNotEmpty, 'FirstThatFits needs a form to show');
    return RenderFirstThatFits();
  }
}

class _FitParentData extends ContainerBoxParentData<RenderBox> {}

class RenderFirstThatFits extends RenderBox
    with
        ContainerRenderObjectMixin<RenderBox, _FitParentData>,
        RenderBoxContainerDefaultsMixin<RenderBox, _FitParentData> {
  RenderBox? _chosen;

  /// The index of the child shown at the last layout.
  int get chosenIndex {
    var i = 0;
    for (var c = firstChild; c != null; c = childAfter(c), i++) {
      if (identical(c, _chosen)) return i;
    }
    return -1;
  }

  @override
  void setupParentData(RenderBox child) {
    if (child.parentData is! _FitParentData) {
      child.parentData = _FitParentData();
    }
  }

  RenderBox _pick(double room, double height) {
    for (var c = firstChild; c != null; c = childAfter(c)) {
      if (c == lastChild || c.getMaxIntrinsicWidth(height) <= room) return c;
    }
    return lastChild!;
  }

  @override
  double computeMinIntrinsicWidth(double height) =>
      lastChild!.getMaxIntrinsicWidth(height);

  @override
  double computeMaxIntrinsicWidth(double height) =>
      firstChild!.getMaxIntrinsicWidth(height);

  @override
  double computeMinIntrinsicHeight(double width) =>
      _pick(width, double.infinity).getMinIntrinsicHeight(width);

  @override
  double computeMaxIntrinsicHeight(double width) =>
      _pick(width, double.infinity).getMaxIntrinsicHeight(width);

  @override
  Size computeDryLayout(BoxConstraints constraints) => constraints.constrain(
      _pick(constraints.maxWidth, constraints.maxHeight)
          .getDryLayout(constraints.loosen()));

  @override
  void performLayout() {
    final chosen = _pick(constraints.maxWidth, constraints.maxHeight);
    _chosen = chosen;
    chosen.layout(constraints.loosen(), parentUsesSize: true);
    size = constraints.constrain(chosen.size);
    (chosen.parentData! as _FitParentData).offset =
        Offset(0, math.max(0, (size.height - chosen.size.height) / 2));
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    final chosen = _chosen;
    if (chosen == null) return;
    context.paintChild(
        chosen, offset + (chosen.parentData! as _FitParentData).offset);
  }

  @override
  bool hitTestChildren(BoxHitTestResult result, {required Offset position}) {
    final chosen = _chosen;
    if (chosen == null) return false;
    return result.addWithPaintOffset(
      offset: (chosen.parentData! as _FitParentData).offset,
      position: position,
      hitTest: (result, transformed) =>
          chosen.hitTest(result, position: transformed),
    );
  }

  @override
  void visitChildrenForSemantics(RenderObjectVisitor visitor) {
    final chosen = _chosen;
    if (chosen != null) visitor(chosen);
  }
}
