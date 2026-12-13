import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:hollow/src/ui/components/overlay_anchor.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/components/overlay_hosts.dart';

/// Hollow-styled tooltip, replacing Material's everywhere. Edge-aware: it
/// repositions to stay inside the window.
///
/// Hide always removes the overlay entry IMMEDIATELY, with no reverse
/// animation, or a parent that rebuilds or leaves the tree mid-hover orphans
/// the tooltip.
class HollowTooltip extends StatefulWidget {
  final String message;
  final Widget child;
  final bool preferBelow;

  /// A new [message] updates an open tooltip in place instead of closing it,
  /// for readouts whose text moves while someone reads them (a closed
  /// tooltip only comes back when the pointer leaves and returns).
  final bool live;

  /// Drawn instead of [message], for a compact list of values (design
  /// language 4.3a). [message] still decides when a [live] tooltip refreshes.
  final Widget? content;

  const HollowTooltip({
    super.key,
    required this.message,
    required this.child,
    this.preferBelow = true,
    this.live = false,
    this.content,
  });

  @override
  State<HollowTooltip> createState() => _HollowTooltipState();
}

class _HollowTooltipState extends State<HollowTooltip>
    with SingleTickerProviderStateMixin {
  OverlayEntry? _entry;
  late final AnimationController _controller;
  late final Animation<double> _opacity;
  late final Animation<Offset> _offset;

  bool _hovering = false;

  @override
  void initState() {
    super.initState();
    _controller = AnimationController(vsync: this);
    _opacity = CurvedAnimation(
      parent: _controller,
      curve: Curves.easeOut,
    );
    _offset = Tween<Offset>(
      begin: const Offset(0, 0.15),
      end: Offset.zero,
    ).animate(CurvedAnimation(
      parent: _controller,
      curve: Curves.easeOut,
    ));
  }

  @override
  void didUpdateWidget(covariant HollowTooltip oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.message == widget.message) return;
    if (!widget.live) {
      _dismiss();
    } else if (_entry != null) {
      // Not now: the entry lives in the Overlay, outside this build's scope.
      WidgetsBinding.instance
          .addPostFrameCallback((_) => _entry?.markNeedsBuild());
    }
  }

  @override
  void deactivate() {
    _dismiss();
    super.deactivate();
  }

  @override
  void dispose() {
    _dismiss();
    _controller.dispose();
    super.dispose();
  }

  /// Kills the tooltip overlay at once, with no animation.
  ///
  /// Never rewinds the controller: `deactivate()` calls this mid-build, and
  /// moving the VALUE notifies the still-mounted transitions inside the entry,
  /// which is a `setState() called during build` crash. [_showTooltip] rewinds
  /// instead, before the next entry is in the tree.
  void _dismiss() {
    OverlayHosts.unregister(this);
    _hovering = false;
    _controller.stop();
    _entry?.remove();
    _entry = null;
  }

  void _showTooltip() {
    if (_entry != null) return;

    final renderBox = context.findRenderObject() as RenderBox;
    final size = renderBox.size;
    final position = overlayAnchorOf(context);
    final target = position + Offset(size.width / 2, size.height / 2);
    var verticalOffset = size.height / 2 + 6;
    // Inside a bar the tooltip clears the bar, not just this control.
    final outer = HollowTooltipAnchor._contextOf(context);
    final outerBox = outer?.findRenderObject() as RenderBox?;
    if (outer != null && outerBox != null && outerBox.hasSize) {
      final top = overlayAnchorOf(outer).dy;
      final bottom =
          overlayAnchorOf(outer, localOffset: Offset(0, outerBox.size.height)).dy;
      verticalOffset = math.max(target.dy - top, bottom - target.dy) + 6;
    }
    // Safe rewind: no entry is mounted, so there is no listener to rebuild.
    _controller
      ..value = 0.0
      ..duration = HollowDurations.exit;

    _entry = OverlayEntry(
      builder: (context) {
        final hollow = HollowTheme.of(context);

        return Positioned.fill(
          // The layout box spans the whole overlay so the delegate places the
          // tooltip against the space it MEASURES, and it must never take
          // pointers, because the hovered control sits underneath.
          child: IgnorePointer(
            child: CustomSingleChildLayout(
              delegate: _TooltipPositionDelegate(
                // `positionDependentBox` flips to the other side when the real
                // tooltip does not fit.
                target: target,
                verticalOffset: verticalOffset,
                preferBelow: widget.preferBelow,
              ),
              child: FadeTransition(
                opacity: _opacity,
                child: SlideTransition(
                  position: _offset,
                  child: Material(
                    color: Colors.transparent,
                    child: Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: HollowSpacing.sm + 2,
                        vertical: HollowSpacing.xs + 2,
                      ),
                      decoration: BoxDecoration(
                        color: hollow.overlay,
                        borderRadius:
                            BorderRadius.circular(hollow.radiusMd),
                        border: Border.all(color: hollow.border),
                      ),
                      child: widget.content ??
                          Text(
                            widget.message,
                            style: HollowTypography.caption.copyWith(
                              color: hollow.textPrimary,
                            ),
                          ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        );
      },
    );

    Overlay.of(context).insert(_entry!);
    OverlayHosts.register(this, _dismiss);
    _controller.forward();
  }

  void _onHoverStart() {
    _hovering = true;
    Future.delayed(const Duration(milliseconds: 400), () {
      if (_hovering && mounted) _showTooltip();
    });
  }

  void _onHoverEnd() {
    _hovering = false;
    _dismiss();
  }

  @override
  Widget build(BuildContext context) {
    return MouseRegion(
      onEnter: (_) => _onHoverStart(),
      onExit: (_) => _onHoverEnd(),
      child: widget.child,
    );
  }
}

/// Makes every [HollowTooltip] inside [child] open clear of [child]'s box
/// rather than its own control: a badge in a floating bar then never covers
/// the bar's edge.
class HollowTooltipAnchor extends StatefulWidget {
  final Widget child;

  const HollowTooltipAnchor({super.key, required this.child});

  static BuildContext? _contextOf(BuildContext context) => context
      .getInheritedWidgetOfExactType<_AnchorScope>()
      ?.box
      .currentContext;

  @override
  State<HollowTooltipAnchor> createState() => _HollowTooltipAnchorState();
}

class _HollowTooltipAnchorState extends State<HollowTooltipAnchor> {
  final _box = GlobalKey();

  @override
  Widget build(BuildContext context) => _AnchorScope(
        box: _box,
        child: KeyedSubtree(key: _box, child: widget.child),
      );
}

class _AnchorScope extends InheritedWidget {
  final GlobalKey box;

  const _AnchorScope({required this.box, required super.child});

  @override
  bool updateShouldNotify(_AnchorScope old) => old.box != box;
}

/// Places the tooltip against the overlay it actually renders in, using the
/// tooltip's MEASURED size.
///
/// [size] is the overlay's own box, not `MediaQuery.size`, and [childSize] is
/// the real tooltip. Estimating either put dock-bar tooltips off the bottom
/// edge, because the desktop title bar makes the overlay shorter than the
/// window and a wrapped tooltip is taller than any flat guess (issue #20).
class _TooltipPositionDelegate extends SingleChildLayoutDelegate {
  final Offset target;
  final double verticalOffset;
  final bool preferBelow;

  const _TooltipPositionDelegate({
    required this.target,
    required this.verticalOffset,
    required this.preferBelow,
  });

  @override
  BoxConstraints getConstraintsForChild(BoxConstraints constraints) {
    // Loose, minus the margin `positionDependentBox` keeps on each side, so a
    // long label wraps instead of running past the edge.
    return constraints.loosen().copyWith(
          maxWidth: math.max(0.0, constraints.maxWidth - _kTooltipMargin * 2),
        );
  }

  @override
  Offset getPositionForChild(Size size, Size childSize) {
    return positionDependentBox(
      size: size,
      childSize: childSize,
      target: target,
      verticalOffset: verticalOffset,
      preferBelow: preferBelow,
      margin: _kTooltipMargin,
    );
  }

  @override
  bool shouldRelayout(_TooltipPositionDelegate old) =>
      old.target != target ||
      old.verticalOffset != verticalOffset ||
      old.preferBelow != preferBelow;
}

const double _kTooltipMargin = 8.0;
