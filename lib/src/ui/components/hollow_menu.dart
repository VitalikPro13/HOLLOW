import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/semantics.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/ui/components/overlay_anchor.dart';
import 'package:hollow/src/theme/hollow_shadows.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The shared right-click / context menu surface (issue #61).
///
/// One primitive behind every context menu in the app. Callers supply
/// [HollowMenuEntry] rows and an anchor; this file owns presentation,
/// positioning, dismissal and keyboard operation.
///
/// A dialog route, never a raw [OverlayEntry]: chat surfaces sit inside
/// `chatSelectionArea`, and a raw overlay under a [SelectionArea] has its taps
/// eaten by the selection gesture arena. [showGeneralDialog] also brings
/// outside-click dismissal, Escape and a focus scope for free.
///
/// `UiScale` wraps the Navigator, so window coordinates (what
/// `details.globalPosition` returns) are NOT this route's space: call sites
/// MUST pass an anchor resolved through `overlayPositionOf` /
/// `overlayAnchorOf`.
///
/// Submenus drill in behind a back row rather than flying out sideways, which
/// mirrors the mobile action sheets and avoids a second layer of flip-and-clamp
/// positioning against the screen edge.
sealed class HollowMenuEntry {
  const HollowMenuEntry();
}

/// One activatable row. Supply either [onTap] or [submenu], not both.
class HollowMenuItem extends HollowMenuEntry {
  final IconData? icon;
  final String label;

  /// What a screen reader says instead of [label], where the row reads short
  /// only because of a caption above it.
  final String? semanticLabel;

  /// Right-aligned hint, e.g. a shortcut or the current value of a setting.
  final String? trailing;

  final VoidCallback? onTap;

  /// Nested entries. When set the row shows a chevron and drills in.
  final List<HollowMenuEntry>? submenu;

  /// Destructive intent: the icon and label take the error tint.
  final bool isDanger;

  /// Renders a check mark in the trailing slot (toggle-style rows).
  final bool isChecked;

  final bool enabled;

  const HollowMenuItem({
    required this.label,
    this.semanticLabel,
    this.icon,
    this.trailing,
    this.onTap,
    this.submenu,
    this.isDanger = false,
    this.isChecked = false,
    this.enabled = true,
  });
}

/// A hairline between groups of rows.
class HollowMenuDivider extends HollowMenuEntry {
  const HollowMenuDivider();
}

/// A small caption above a group.
class HollowMenuSection extends HollowMenuEntry {
  final String label;
  const HollowMenuSection(this.label);
}

/// A non-interactive sentence at the top of a menu, for when the menu has to
/// SAY something before it offers anything.
///
/// Unlike [HollowMenuSection] it wraps, reads as prose and never highlights on
/// hover, because there is nothing here to press.
class HollowMenuNote extends HollowMenuEntry {
  final String text;
  const HollowMenuNote(this.text);
}

/// An arbitrary widget row, e.g. the quick reaction strip on the message menu.
///
/// The child is responsible for dismissing the menu; [HollowMenuScope.dismiss]
/// is available from its context.
class HollowMenuCustom extends HollowMenuEntry {
  final Widget child;

  /// Pads the child the way an item pads its content, so a panel of controls
  /// between items starts and ends on the items' edges.
  final bool alignToRows;

  const HollowMenuCustom(this.child, {this.alignToRows = false});
}

/// Lets a [HollowMenuCustom] child close the menu it lives in.
class HollowMenuScope extends InheritedWidget {
  final VoidCallback _dismiss;

  const HollowMenuScope({
    super.key,
    required VoidCallback dismiss,
    required super.child,
  }) : _dismiss = dismiss;

  static void dismiss(BuildContext context) {
    // Read-only lookup: registering a dependency from inside a tap callback
    // would rebuild the row for a widget that is about to be torn down.
    final scope = context
        .getElementForInheritedWidgetOfExactType<HollowMenuScope>()
        ?.widget as HollowMenuScope?;
    scope?._dismiss.call();
  }

  @override
  bool updateShouldNotify(HollowMenuScope oldWidget) => false;
}

/// Wraps anything that has a context menu, so the menu has more than one way in
/// (issue #61).
///
/// Right click is a POINTER route, and several of these menus own actions that
/// live nowhere else, so this adds the two standard alternatives: Menu key /
/// Shift+F10 while the wrapped control has focus (scoped to this subtree, so it
/// never collides with the app shortcuts), and a "Show menu" screen-reader
/// action. The child must be focusable for the keyboard route to reach it;
/// [HollowPressable] and [HollowButton] both are.
class ContextMenuTarget extends StatelessWidget {
  final Widget child;

  /// Opens the menu. [anchor] is already in OVERLAY space — pass it straight
  /// to [showHollowMenu].
  final void Function(Offset anchor) onOpen;

  /// The screen-reader action label. Say what the menu is FOR when the
  /// default reads as vague ("Channel actions", "Member actions").
  final String semanticLabel;

  /// False leaves [child] alone entirely: no gestures, no shortcuts, no
  /// semantics action. Use it for rows whose menu would be empty.
  final bool enabled;

  final HitTestBehavior behavior;

  /// A long press with a finger or pen opens the same menu, for a touch
  /// screen with no right click. Off by default: a long press already drags
  /// server and folder tiles. Never a mouse long press.
  final bool longPressOnTouch;

  const ContextMenuTarget({
    super.key,
    required this.child,
    required this.onOpen,
    this.semanticLabel = 'Show menu',
    this.enabled = true,
    this.behavior = HitTestBehavior.deferToChild,
    this.longPressOnTouch = false,
  });

  static const _touchKinds = {
    PointerDeviceKind.touch,
    PointerDeviceKind.stylus,
    PointerDeviceKind.invertedStylus,
  };

  /// Opens the menu hanging off the control itself, for the keyboard and
  /// assistive-tech routes, which have no pointer position.
  void _openAtWidget(BuildContext context) {
    final box = context.findRenderObject() as RenderBox?;
    final size = box?.hasSize == true ? box!.size : Size.zero;
    // Bottom-left of the control, where a menu-key press opens a menu
    // everywhere else on the platform.
    onOpen(overlayAnchorOf(context, localOffset: Offset(0, size.height)));
  }

  @override
  Widget build(BuildContext context) {
    if (!enabled) return child;
    return Builder(
      builder: (innerContext) => Semantics(
        customSemanticsActions: {
          CustomSemanticsAction(label: semanticLabel): () =>
              _openAtWidget(innerContext),
        },
        child: Shortcuts(
          shortcuts: const <ShortcutActivator, Intent>{
            SingleActivator(LogicalKeyboardKey.contextMenu):
                _ShowContextMenuIntent(),
            SingleActivator(LogicalKeyboardKey.f10, shift: true):
                _ShowContextMenuIntent(),
          },
          child: Actions(
            actions: <Type, Action<Intent>>{
              _ShowContextMenuIntent:
                  CallbackAction<_ShowContextMenuIntent>(onInvoke: (_) {
                _openAtWidget(innerContext);
                return null;
              }),
            },
            child: GestureDetector(
              behavior: behavior,
              onSecondaryTapUp: (details) =>
                  onOpen(overlayPositionOf(innerContext, details.globalPosition)),
              child: longPressOnTouch
                  ? GestureDetector(
                      behavior: behavior,
                      supportedDevices: _touchKinds,
                      onLongPressStart: (details) => onOpen(overlayPositionOf(
                          innerContext, details.globalPosition)),
                      child: child,
                    )
                  : child,
            ),
          ),
        ),
      ),
    );
  }
}

class _ShowContextMenuIntent extends Intent {
  const _ShowContextMenuIntent();
}

const double _kMenuMinWidth = 210;
const double _kMenuMaxWidth = 320;

/// The gap between the menu's frame and every row's hover, the same on all
/// four sides.
const double _kMenuInset = HollowSpacing.xs;

/// A row's own side padding: its text sits this far inside its hover.
const double _kMenuRowPadding = HollowSpacing.sm;

/// Builds a menu's rows inside a [Consumer], so an open menu redraws instead of
/// showing what was true when it opened.
typedef HollowMenuBuilder = List<HollowMenuEntry> Function(
    BuildContext context, WidgetRef ref);

/// Opens a context menu at [anchor].
///
/// [anchor] must already be in overlay space: pass
/// `overlayPositionOf(context, details.globalPosition)` for a pointer position,
/// or `overlayAnchorOf(context)` to hang the menu off a widget.
///
/// [builder] re-runs whenever anything it watches changes, so rows must read
/// live state through its `ref` rather than closing over a snapshot.
///
/// [alignEnd] makes [anchor] the menu's top-RIGHT corner, for a trigger that
/// sits at the trailing edge of its panel and would otherwise open over the
/// panel beside it.
///
/// [above] ends the menu at [anchor] even where it would fit below, for a
/// trigger in a bar at the foot of its pane: a short menu, or one that shrinks
/// while open, would otherwise drop over the bar.
Future<void> showHollowMenu({
  required BuildContext context,
  required Offset anchor,
  required HollowMenuBuilder builder,
  double minWidth = _kMenuMinWidth,
  double maxWidth = _kMenuMaxWidth,
  bool alignEnd = false,
  bool above = false,
  double? aboveY,
  String barrierLabel = 'Dismiss menu',
}) {
  return showGeneralDialog<void>(
    context: context,
    barrierDismissible: true,
    barrierLabel: barrierLabel,
    barrierColor: Colors.transparent,
    transitionDuration: HollowDurations.fast,
    // Built ONCE in pageBuilder: transitionBuilder reruns every animation
    // frame, and the host owns the drill-in state.
    pageBuilder: (_, _, _) => _HollowMenuHost(
      anchor: anchor,
      aboveY: aboveY,
      alignEnd: alignEnd,
      above: above,
      entriesBuilder: builder,
      minWidth: minWidth,
      maxWidth: maxWidth,
    ),
    transitionBuilder: (_, animation, _, child) {
      final scale = CurvedAnimation(
        parent: animation,
        curve: HollowCurves.enter,
        reverseCurve: HollowCurves.exit,
      );
      // The route has one duration, so the exit fade finishes in its first
      // two thirds: a menu leaves in HollowDurations.exit.
      final fade = CurvedAnimation(
        parent: animation,
        curve: HollowCurves.enter,
        reverseCurve: const Interval(1 / 3, 1, curve: HollowCurves.exit),
      );
      // The transition wraps the full-screen host, so the scale origin must
      // be the click point in screen fractions; a corner of the SCREEN would
      // slide the menu in from across the window.
      return LayoutBuilder(builder: (context, constraints) {
        final size = constraints.biggest;
        final origin = Alignment(
          size.width > 0 ? anchor.dx / size.width * 2 - 1 : 0,
          size.height > 0 ? anchor.dy / size.height * 2 - 1 : 0,
        );
        return FadeTransition(
          opacity: fade,
          child: ScaleTransition(
            scale: Tween<double>(begin: HollowMotion.popoverScale, end: 1.0)
                .animate(scale),
            alignment: origin,
            child: child,
          ),
        );
      });
    },
  );
}

class _HollowMenuHost extends StatefulWidget {
  final Offset anchor;
  final double? aboveY;
  final bool alignEnd;
  final bool above;
  final HollowMenuBuilder entriesBuilder;
  final double minWidth;
  final double maxWidth;

  const _HollowMenuHost({
    required this.anchor,
    this.aboveY,
    required this.alignEnd,
    required this.above,
    required this.entriesBuilder,
    required this.minWidth,
    required this.maxWidth,
  });

  @override
  State<_HollowMenuHost> createState() => _HollowMenuHostState();
}

class _HollowMenuHostState extends State<_HollowMenuHost> {
  /// Drill-in position as a PATH of row indices into the freshly built entries.
  /// A captured submenu list would go stale the moment the state behind it is
  /// edited, which is the whole point of rebuilding.
  final List<int> _path = [];

  /// Pops THIS route by identity: `Navigator.pop()` guesses at the topmost
  /// route, and an action that opens its own dialog makes that guess wrong.
  void _dismiss() {
    if (!mounted) return;
    final route = ModalRoute.of(context);
    if (route == null || !route.isActive) return;
    final navigator = Navigator.of(context);
    if (route.isCurrent) {
      navigator.pop();
    } else {
      navigator.removeRoute(route);
    }
  }

  /// Closes the menu, THEN runs the action on the next frame. An action that
  /// opens its own dialog would otherwise race the pop and leave the menu
  /// sitting behind that dialog, visible and inert.
  void _activate(VoidCallback action) {
    _dismiss();
    WidgetsBinding.instance.addPostFrameCallback((_) => action());
  }

  void _push(int index) => setState(() => _path.add(index));

  void _pop() {
    if (_path.isEmpty) return;
    setState(() => _path.removeLast());
  }

  /// Walks [_path] through [root] to the entries currently on screen, falling
  /// back to the root when a submenu's parent row has disappeared.
  ({List<HollowMenuEntry> entries, String? title}) _resolve(
      List<HollowMenuEntry> root) {
    var current = root;
    String? title;
    for (final index in _path) {
      if (index < 0 || index >= current.length) {
        return (entries: root, title: null);
      }
      final item = current[index];
      if (item is! HollowMenuItem) return (entries: root, title: null);
      final submenu = item.submenu;
      if (submenu == null || submenu.isEmpty) {
        return (entries: root, title: null);
      }
      title = item.label;
      current = submenu;
    }
    return (entries: current, title: title);
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);

    return HollowMenuScope(
      dismiss: _dismiss,
      child: CustomSingleChildLayout(
        delegate: _MenuLayoutDelegate(widget.anchor,
            alignEnd: widget.alignEnd,
            above: widget.above,
            aboveY: widget.aboveY),
        child: ConstrainedBox(
          constraints: BoxConstraints(
            minWidth: widget.minWidth,
            maxWidth: widget.maxWidth,
          ),
          child: Material(
            // showHollowDialog overlays need a Material ancestor or every
            // Text picks up the yellow debug underline.
            type: MaterialType.transparency,
            child: Container(
              decoration: BoxDecoration(
                color: hollow.overlay,
                borderRadius: BorderRadius.circular(hollow.radiusMd),
                border: Border.all(color: hollow.border),
                boxShadow: HollowShadows.float,
              ),
              clipBehavior: Clip.antiAlias,
              child: AnimatedSize(
                duration: HollowDurations.fast,
                curve: HollowCurves.enter,
                alignment: Alignment.topCenter,
                child: Consumer(
                  builder: (context, ref, _) {
                    final frame =
                        _resolve(widget.entriesBuilder(context, ref));
                    // No scrollbar gutter: it would leave a wider gap on the
                    // right of every row's hover than on the left. The one
                    // inset on all four sides is what every hover keeps.
                    return ScrollConfiguration(
                      behavior: ScrollConfiguration.of(context)
                          .copyWith(scrollbars: false),
                      child: SingleChildScrollView(
                        padding: const EdgeInsets.all(_kMenuInset),
                        child: Column(
                          mainAxisSize: MainAxisSize.min,
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            if (frame.title != null)
                              _MenuBackRow(title: frame.title!, onTap: _pop),
                            for (var i = 0; i < frame.entries.length; i++)
                              _buildEntry(hollow, frame.entries[i], i),
                          ],
                        ),
                      ),
                    );
                  },
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildEntry(HollowTheme hollow, HollowMenuEntry entry, int index) {
    switch (entry) {
      case HollowMenuDivider():
        return Padding(
          padding: const EdgeInsets.symmetric(vertical: HollowSpacing.xs),
          child: Divider(height: 1, thickness: 1, color: hollow.border),
        );
      case HollowMenuSection(:final label):
        return Padding(
          padding: const EdgeInsets.fromLTRB(
            _kMenuRowPadding,
            HollowSpacing.sm,
            _kMenuRowPadding,
            HollowSpacing.xxs,
          ),
          child: Text(
            label,
            style: HollowTypography.caption.copyWith(
              color: hollow.textTertiary,
              fontWeight: FontWeight.w500,
            ),
          ),
        );
      case HollowMenuNote(:final text):
        return Padding(
          padding: const EdgeInsets.fromLTRB(
            _kMenuRowPadding,
            HollowSpacing.sm,
            _kMenuRowPadding,
            HollowSpacing.xs,
          ),
          child: Text(
            text,
            style: HollowTypography.bodySmall.copyWith(
              color: hollow.textSecondary,
              height: 1.35,
            ),
          ),
        );
      case HollowMenuCustom(:final child, :final alignToRows):
        return Padding(
          padding: alignToRows
              ? const EdgeInsets.symmetric(
                  horizontal: _kMenuRowPadding,
                  vertical: HollowSpacing.sm,
                )
              : const EdgeInsets.only(bottom: HollowSpacing.xs),
          child: child,
        );
      case HollowMenuItem():
        return _MenuRow(
          item: entry,
          onActivate: () {
            final submenu = entry.submenu;
            if (submenu != null && submenu.isNotEmpty) {
              _push(index);
              return;
            }
            final tap = entry.onTap;
            if (tap != null) _activate(tap);
          },
        );
    }
  }
}

/// Header row of a drilled-in submenu: chevron plus the parent's label.
class _MenuBackRow extends StatelessWidget {
  final String title;
  final VoidCallback onTap;

  const _MenuBackRow({required this.title, required this.onTap});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        HollowPressable(
          onTap: onTap,
          subtle: true,
          hoverColor: hollow.hover,
          borderRadius: BorderRadius.circular(hollow.radiusXs),
          padding: const EdgeInsets.symmetric(
            horizontal: _kMenuRowPadding,
            vertical: HollowSpacing.sm,
          ),
          child: Row(
            children: [
              Icon(LucideIcons.chevronLeft, size: 16, color: hollow.textSecondary),
              const SizedBox(width: HollowSpacing.sm),
              Expanded(
                child: Text(
                  title,
                  style: HollowTypography.label.copyWith(
                    color: hollow.textPrimary,
                    fontWeight: FontWeight.w600,
                  ),
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ],
          ),
        ),
        Padding(
          padding: const EdgeInsets.symmetric(vertical: HollowSpacing.xs),
          child: Divider(height: 1, thickness: 1, color: hollow.border),
        ),
      ],
    );
  }
}

class _MenuRow extends StatelessWidget {
  final HollowMenuItem item;
  final VoidCallback onActivate;

  const _MenuRow({required this.item, required this.onActivate});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final hasSubmenu = item.submenu != null && item.submenu!.isNotEmpty;
    final enabled = item.enabled && (item.onTap != null || hasSubmenu);
    final tint = item.isDanger ? hollow.error : hollow.textPrimary;
    final iconTint = item.isDanger ? hollow.error : hollow.textSecondary;

    final row = HollowPressable(
      onTap: enabled ? onActivate : null,
      disabled: !enabled,
      subtle: true,
      // Never animate from Colors.transparent here.
      hoverColor: item.isDanger
          ? hollow.error.withValues(alpha: 0.12)
          : hollow.hover,
      borderRadius: BorderRadius.circular(hollow.radiusXs),
      padding: const EdgeInsets.symmetric(
        horizontal: _kMenuRowPadding,
        vertical: HollowSpacing.sm,
      ),
      child: Row(
        children: [
          if (item.icon != null) ...[
            Icon(item.icon, size: 16, color: iconTint),
            const SizedBox(width: HollowSpacing.sm),
          ],
          Expanded(
            child: Text(
              item.label,
              semanticsLabel: item.semanticLabel,
              style: HollowTypography.label.copyWith(color: tint),
              overflow: TextOverflow.ellipsis,
            ),
          ),
          if (item.trailing != null) ...[
            const SizedBox(width: HollowSpacing.sm),
            Text(
              item.trailing!,
              style: HollowTypography.caption.copyWith(
                color: hollow.textTertiary,
              ),
            ),
          ],
          if (item.isChecked) ...[
            const SizedBox(width: HollowSpacing.xs),
            Icon(LucideIcons.check, size: 14, color: hollow.accent),
          ],
          if (hasSubmenu) ...[
            const SizedBox(width: HollowSpacing.xs),
            Icon(
              LucideIcons.chevronRight,
              size: 14,
              color: hollow.textTertiary,
            ),
          ],
        ],
      ),
    );
    // The check mark is only drawn; a row without one says nothing, since most
    // rows are no switch.
    return item.isChecked
        ? MergeSemantics(child: Semantics(checked: true, child: row))
        : row;
  }
}

/// Positions the menu at the anchor, flipping and clamping against the screen
/// edges using the child's MEASURED size rather than an estimate.
class _MenuLayoutDelegate extends SingleChildLayoutDelegate {
  final Offset anchor;
  final bool alignEnd;
  final bool above;

  /// Where a menu flipped upward ends, when that is not [anchor] (a popover
  /// under a row flips to above the row, never over it).
  final double? aboveY;
  static const double _margin = 8;

  const _MenuLayoutDelegate(this.anchor,
      {this.alignEnd = false, this.above = false, this.aboveY});

  @override
  BoxConstraints getConstraintsForChild(BoxConstraints constraints) {
    return BoxConstraints.loose(Size(
      constraints.maxWidth - _margin * 2,
      constraints.maxHeight - _margin * 2,
    ));
  }

  @override
  Offset getPositionForChild(Size size, Size childSize) {
    // Down-right of the cursor, flipped when that would overflow and clamped so
    // the menu is never partly off screen.
    var x = alignEnd ? anchor.dx - childSize.width : anchor.dx;
    if (!alignEnd && x + childSize.width > size.width - _margin) {
      x = anchor.dx - childSize.width;
    }
    var y = anchor.dy;
    if (above || y + childSize.height > size.height - _margin) {
      y = (aboveY ?? anchor.dy) - childSize.height;
    }
    return Offset(
      x.clamp(_margin, (size.width - childSize.width - _margin).clamp(_margin, double.infinity)),
      y.clamp(_margin, (size.height - childSize.height - _margin).clamp(_margin, double.infinity)),
    );
  }

  @override
  bool shouldRelayout(_MenuLayoutDelegate oldDelegate) =>
      oldDelegate.anchor != anchor ||
      oldDelegate.alignEnd != alignEnd ||
      oldDelegate.above != above ||
      oldDelegate.aboveY != aboveY;
}
