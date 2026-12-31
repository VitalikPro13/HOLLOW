import 'package:flutter/gestures.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';

/// The setting [target] names. When Settings opens on it
/// ([settingsTargetProvider]), its page is scrolled to bring it into view, and
/// held there while the rows above it load and push it down, until the person
/// presses or scrolls anything.
class SettingsTargetRow extends ConsumerStatefulWidget {
  final SettingsTarget target;
  final Widget child;

  const SettingsTargetRow(
      {super.key, required this.target, required this.child});

  @override
  ConsumerState<SettingsTargetRow> createState() => _SettingsTargetRowState();
}

class _SettingsTargetRowState extends ConsumerState<SettingsTargetRow> {
  /// Where the row lands, as a share of the room around it: enough above it to
  /// show which section it is in.
  static const _alignment = 0.3;

  bool _holding = false;
  bool _frameAsked = false;

  /// The row's top within the page, and the page's offset, as last left.
  double? _rowTop;
  double? _pageAt;

  @override
  void initState() {
    super.initState();
    if (ref.read(settingsTargetProvider) == widget.target) _hold();
  }

  @override
  void dispose() {
    _release();
    super.dispose();
  }

  void _hold() {
    _rowTop = null;
    if (!_holding) {
      _holding = true;
      GestureBinding.instance.pointerRouter.addGlobalRoute(_onPointer);
    }
    _checkAfterFrame();
    WidgetsBinding.instance.ensureVisualUpdate();
  }

  void _release() {
    if (!_holding) return;
    _holding = false;
    GestureBinding.instance.pointerRouter.removeGlobalRoute(_onPointer);
  }

  void _onPointer(PointerEvent event) {
    if (event is PointerDownEvent) _release();
  }

  void _checkAfterFrame() {
    if (_frameAsked) return;
    _frameAsked = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _frameAsked = false;
      if (!mounted || !_holding) return;
      _keepInView();
      if (_holding) _checkAfterFrame();
    });
  }

  void _keepInView() {
    final asked = ref.read(settingsTargetProvider.notifier);
    if (asked.state == widget.target) asked.state = null;
    final page = Scrollable.maybeOf(context)?.position;
    final row = context.findRenderObject();
    if (page == null || row is! RenderBox || !row.hasSize) return;
    final top = RenderAbstractViewport.of(row).getOffsetToReveal(row, 0).offset;
    if (top == _rowTop) {
      // The row did not move but the page did: a wheel, the keyboard or a
      // screen reader, which press nothing.
      if (page.pixels != _pageAt) _release();
      return;
    }
    _rowTop = top;
    final room = page.viewportDimension - row.size.height;
    page.jumpTo((top - (room > 0 ? room * _alignment : 0))
        .clamp(page.minScrollExtent, page.maxScrollExtent));
    _pageAt = page.pixels;
  }

  @override
  Widget build(BuildContext context) {
    ref.listen(settingsTargetProvider, (_, asked) {
      if (asked == widget.target) _hold();
    });
    return widget.child;
  }
}
