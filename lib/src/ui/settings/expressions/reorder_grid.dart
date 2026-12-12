import 'package:flutter/widgets.dart';

import '../../animations/hollow_curves.dart';
import '../../../theme/hollow_spacing.dart';

/// A wrapping grid whose cells drag to a new place: stickers in a pack, your
/// own GIFs. Drop a cell on another to put it there; the new order shows at
/// once and [onReorder] saves it.
class ReorderGrid extends StatefulWidget {
  /// One stable key per cell, in order.
  final List<String> keys;

  /// A cell's width; null fills the row evenly.
  final double? cellSize;
  final int minCellsPerRow;
  final double gap;
  final double runGap;

  /// Off on a phone outside Arrange, where a hold opens the cell's sheet.
  final bool dragEnabled;
  final Future<void> Function(List<String> order) onReorder;
  final Widget Function(BuildContext context, int index, double width)
      cellBuilder;

  const ReorderGrid({
    super.key,
    required this.keys,
    required this.onReorder,
    required this.cellBuilder,
    this.cellSize,
    this.minCellsPerRow = 3,
    this.gap = HollowSpacing.xs,
    this.runGap = HollowSpacing.xs,
    this.dragEnabled = true,
  });

  @override
  State<ReorderGrid> createState() => _ReorderGridState();
}

class _ReorderGridState extends State<ReorderGrid> {
  late List<String> _order = [...widget.keys];
  String? _over;

  @override
  void didUpdateWidget(covariant ReorderGrid old) {
    super.didUpdateWidget(old);
    _order = [...widget.keys];
  }

  void _drop(String moving, String target) {
    final from = _order.indexOf(moving);
    final to = _order.indexOf(target);
    if (from < 0 || to < 0 || from == to) return;
    setState(() {
      _order.removeAt(from);
      _order.insert(to, moving);
      _over = null;
    });
    widget.onReorder([..._order]);
  }

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(builder: (context, box) {
      final gap = widget.gap;
      final fixed = widget.cellSize;
      final perRow = fixed == null
          ? widget.minCellsPerRow
          : ((box.maxWidth + gap) / (fixed + gap))
              .floor()
              .clamp(widget.minCellsPerRow, 12);
      final width = fixed ?? (box.maxWidth - (perRow - 1) * gap) / perRow;
      final byKey = {
        for (final (i, k) in widget.keys.indexed) k: i,
      };
      return Wrap(
        spacing: gap,
        runSpacing: widget.runGap,
        children: [
          for (final key in _order)
            if (byKey[key] case final index?)
              _cell(context, key, index, width),
        ],
      );
    });
  }

  Widget _cell(BuildContext context, String key, int index, double width) {
    final cell = widget.cellBuilder(context, index, width);
    if (!widget.dragEnabled) return KeyedSubtree(key: ValueKey(key), child: cell);
    return DragTarget<String>(
      key: ValueKey(key),
      onWillAcceptWithDetails: (d) {
        final ok = d.data != key;
        if (ok && _over != key) setState(() => _over = key);
        return ok;
      },
      onLeave: (_) {
        if (_over == key) setState(() => _over = null);
      },
      onAcceptWithDetails: (d) => _drop(d.data, key),
      builder: (context, _, _) => Draggable<String>(
        data: key,
        feedback: SizedBox(width: width, child: cell),
        childWhenDragging: AnimatedOpacity(
          opacity: 0.3,
          duration: HollowDurations.fast,
          child: cell,
        ),
        child: AnimatedOpacity(
          // The cell it would land on dims a little, so the drop reads.
          opacity: _over == key ? 0.6 : 1,
          duration: HollowDurations.fast,
          child: cell,
        ),
      ),
    );
  }
}
