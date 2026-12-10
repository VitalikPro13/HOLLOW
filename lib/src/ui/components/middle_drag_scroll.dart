import 'package:flutter/gestures.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/widgets.dart';
import 'package:hollow/src/theme/hollow_shadows.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Holding the middle mouse button over [child] scrolls it (#188): the
/// pointer's distance above or below the press point sets the speed and the
/// direction, and releasing stops it.
///
/// Hold only, never a click-to-toggle mode: a middle click stays free for the
/// paste Linux gives it, and a press that never leaves the dead zone scrolls
/// nothing. Raw pointer events, so no gesture in [child] (text selection, the
/// list's own drag) loses its arena to it.
class MiddleDragScroll extends StatefulWidget {
  /// Scrolls the content by [down] logical pixels, positive toward what lies
  /// below the viewport. Returns false when it could not scroll at all.
  final bool Function(double down) onScrollBy;

  /// Whether there is anything to scroll at the press. A wrapper that answers
  /// no leaves the hold to the next one out (a short nested list, a
  /// multiline field); null always takes it.
  final bool Function()? canScroll;

  final Widget child;

  const MiddleDragScroll({
    super.key,
    required this.onScrollBy,
    this.canScroll,
    required this.child,
  });

  /// [child] scrolled through [controller], when it drives exactly one
  /// vertical position (a shared controller gives no single answer).
  factory MiddleDragScroll.controller({
    Key? key,
    required ScrollController controller,
    required Widget child,
  }) =>
      MiddleDragScroll(
        key: key,
        canScroll: () => _scrollsVertically(controller),
        onScrollBy: (down) {
          if (!_scrollsVertically(controller)) return false;
          final p = controller.position;
          final signed =
              p.axisDirection == AxisDirection.up ? -down : down;
          final to = (p.pixels + signed)
              .clamp(p.minScrollExtent, p.maxScrollExtent)
              .toDouble();
          if (to != p.pixels) p.jumpTo(to);
          return true;
        },
        child: child,
      );

  static bool _scrollsVertically(ScrollController controller) {
    if (controller.positions.length != 1) return false;
    final p = controller.position;
    return p.axis == Axis.vertical &&
        p.hasContentDimensions &&
        p.maxScrollExtent > p.minScrollExtent;
  }

  /// Pointer travel from the press point that still scrolls nothing.
  static const double deadZone = 12;

  /// Scroll speed, in logical pixels a second, for a pointer [offset] from the
  /// press point (negative = above it).
  static double speedFor(double offset) {
    final past = offset.abs() - deadZone;
    if (past <= 0) return 0;
    final speed = (6 * past + 0.05 * past * past).clamp(0.0, _maxSpeed);
    return offset < 0 ? -speed : speed;
  }

  static const double _maxSpeed = 6000;

  @override
  State<MiddleDragScroll> createState() => _MiddleDragScrollState();
}

/// The pointer a nested [MiddleDragScroll] already took: the innermost one
/// under the press hears it first, and the ones around it leave it alone.
int? _claimedPointer;

class _MiddleDragScrollState extends State<MiddleDragScroll>
    with SingleTickerProviderStateMixin {
  /// Runs only while the button is held, never idle.
  late final Ticker _ticker = createTicker(_tick);

  int? _pointer;
  Offset? _anchor;
  double _offset = 0;
  Duration _last = Duration.zero;

  /// Shown once the hold is clearly a scroll, so a plain middle click never
  /// flashes the anchor.
  bool _scrolling = false;

  @override
  void dispose() {
    _ticker.dispose();
    super.dispose();
  }

  void _down(PointerDownEvent event) {
    if (event.kind != PointerDeviceKind.mouse ||
        event.buttons != kMiddleMouseButton ||
        _claimedPointer == event.pointer ||
        !(widget.canScroll?.call() ?? true)) {
      return;
    }
    _claimedPointer = event.pointer;
    _pointer = event.pointer;
    _anchor = event.localPosition;
    _offset = 0;
    _last = Duration.zero;
    _ticker.start();
  }

  void _move(PointerMoveEvent event) {
    final anchor = _anchor;
    if (event.pointer != _pointer || anchor == null) return;
    if (event.buttons & kMiddleMouseButton == 0) {
      _stop();
      return;
    }
    _offset = event.localPosition.dy - anchor.dy;
    if (!_scrolling && _offset.abs() > MiddleDragScroll.deadZone) {
      setState(() => _scrolling = true);
    }
  }

  void _end(PointerEvent event) {
    if (event.pointer == _pointer) _stop();
  }

  void _stop() {
    if (_claimedPointer == _pointer) _claimedPointer = null;
    _pointer = null;
    _anchor = null;
    _offset = 0;
    if (_ticker.isActive) _ticker.stop();
    if (_scrolling) setState(() => _scrolling = false);
  }

  void _tick(Duration elapsed) {
    final dt = (elapsed - _last).inMicroseconds / Duration.microsecondsPerSecond;
    _last = elapsed;
    final speed = MiddleDragScroll.speedFor(_offset);
    if (speed == 0 || dt <= 0) return;
    widget.onScrollBy(speed * dt);
  }

  @override
  Widget build(BuildContext context) {
    final anchor = _anchor;
    return Listener(
      behavior: HitTestBehavior.translucent,
      onPointerDown: _down,
      onPointerMove: _move,
      onPointerUp: _end,
      onPointerCancel: _end,
      child: MouseRegion(
        cursor: _scrolling ? SystemMouseCursors.resizeUpDown : MouseCursor.defer,
        child: Stack(
          fit: StackFit.passthrough,
          clipBehavior: Clip.none,
          children: [
            widget.child,
            if (_scrolling && anchor != null)
              Positioned(
                left: anchor.dx - _kAnchorSize / 2,
                top: anchor.dy - _kAnchorSize / 2,
                child: const IgnorePointer(child: _AnchorGlyph()),
              ),
          ],
        ),
      ),
    );
  }
}

const double _kAnchorSize = 24;

/// The press point while holding: where the pointer must return to stop.
class _AnchorGlyph extends StatelessWidget {
  const _AnchorGlyph();

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Container(
      width: _kAnchorSize,
      height: _kAnchorSize,
      alignment: Alignment.center,
      decoration: BoxDecoration(
        color: hollow.overlay,
        shape: BoxShape.circle,
        border: Border.all(color: hollow.border),
        boxShadow: HollowShadows.float,
      ),
      child: Icon(
        LucideIcons.chevronsUpDown,
        size: 16,
        color: hollow.textSecondary,
      ),
    );
  }
}
