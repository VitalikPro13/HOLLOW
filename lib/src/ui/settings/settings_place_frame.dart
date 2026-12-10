import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/layout_provider.dart';
import 'package:hollow/src/theme/hollow_shadows.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_count_badge.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/ime_keys.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/shell/user_bar.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The rail's width, a navigation sidebar's (design language 5.2).
const double kSettingsRailWidth = 240;

/// The page column's widest, set by the prose in its rows.
const double kSettingsPageMaxWidth = 720;

/// Where the rail's visible edge starts: its header and the item fills all
/// line up on it.
const double _railEdgeInset = HollowSpacing.md;

const _pagePadding = EdgeInsets.fromLTRB(
  HollowSpacing.xxl,
  HollowSpacing.xl,
  HollowSpacing.xxxl,
  HollowSpacing.xxxl + HollowSpacing.xxxl,
);

/// The frame of a settings place (Settings, a server's settings): a rail on
/// chrome beside a page column, a close button and one floating bar.
///
/// On a wide window the rail and its page centre as a PAIR, the rail's chrome
/// running out to the left edge; below that width the pair hugs the left edge.
/// Either way every region touches an edge of the window. In Classic the place
/// covers the channel sidebar, so your user bar stays under the rail; Dock
/// needs none, the dock holds you.
class SettingsPlaceFrame extends ConsumerStatefulWidget {
  final Widget rail;

  /// The page on screen; keyed by the caller so a switch resets its state.
  final Widget page;

  /// [page] is a [SettingsSliverPage].
  final bool sliverPage;
  final ScrollController? scroll;
  final String closeLabel;
  final String closeTooltip;
  final VoidCallback onClose;

  /// Escape leaves the innermost layer first; returns false when nothing
  /// inside took it, and the place closes.
  final bool Function()? onEscape;

  /// The unsaved-changes bar, floating over the page's foot.
  final Widget? bottomBar;

  const SettingsPlaceFrame({
    super.key,
    required this.rail,
    required this.page,
    required this.closeLabel,
    required this.closeTooltip,
    required this.onClose,
    this.sliverPage = false,
    this.scroll,
    this.onEscape,
    this.bottomBar,
  });

  @override
  ConsumerState<SettingsPlaceFrame> createState() => _SettingsPlaceFrameState();
}

class _SettingsPlaceFrameState extends ConsumerState<SettingsPlaceFrame> {
  @override
  void initState() {
    super.initState();
    FocusManager.instance.addLateKeyEventHandler(_onUnhandledKey);
  }

  @override
  void dispose() {
    FocusManager.instance.removeLateKeyEventHandler(_onUnhandledKey);
    super.dispose();
  }

  KeyEventResult _onKey(FocusNode node, KeyEvent event) {
    if (event is! KeyDownEvent ||
        event.logicalKey != LogicalKeyboardKey.escape ||
        keyBelongsToFocusedIme(event)) {
      return KeyEventResult.ignored;
    }
    if (!(widget.onEscape?.call() ?? false)) widget.onClose();
    return KeyEventResult.handled;
  }

  /// Escape nothing took, with focus outside the place (the autofocus loses
  /// to a node the scope already focused): still the place's, unless a route
  /// covers it.
  KeyEventResult _onUnhandledKey(KeyEvent event) {
    if (!mounted || !(ModalRoute.of(context)?.isCurrent ?? true)) {
      return KeyEventResult.ignored;
    }
    return _onKey(FocusManager.instance.rootScope, event);
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final classic = ref.watch(layoutModeProvider) == LayoutMode.classic;
    return Focus(
      autofocus: true,
      onKeyEvent: _onKey,
      child: LayoutBuilder(builder: (context, constraints) {
        // Centre what the eye reads as the block: from the rail's left edge
        // to the page column's end, so the gaps either side measure the same.
        const visible = kSettingsRailWidth -
            _railEdgeInset +
            HollowSpacing.xxl +
            kSettingsPageMaxWidth;
        final bleed = ((constraints.maxWidth - visible) / 2 - _railEdgeInset)
            .clamp(0.0, double.infinity)
            .floorToDouble();
        return ColoredBox(
          color: hollow.background,
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              if (classic)
                SizedBox(
                  width: bleed + kSettingsRailWidth,
                  child: Column(
                    children: [
                      Expanded(
                        child: Row(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            if (bleed > 0)
                              SizedBox(
                                  width: bleed,
                                  child: ColoredBox(color: hollow.surface)),
                            widget.rail,
                          ],
                        ),
                      ),
                      _RailUserBar(inset: bleed),
                    ],
                  ),
                )
              else ...[
                if (bleed > 0)
                  SizedBox(
                      width: bleed, child: ColoredBox(color: hollow.surface)),
                widget.rail,
              ],
              Expanded(
                child: Stack(
                  children: [
                    Positioned.fill(
                      child: FocusTraversalGroup(
                        policy: ReadingOrderTraversalPolicy(),
                        child: SettingsScrollView(
                          controller: widget.scroll,
                          padding: _pagePadding,
                          maxWidth: kSettingsPageMaxWidth,
                          slivers: widget.sliverPage,
                          page: widget.page,
                        ),
                      ),
                    ),
                    Positioned(
                      top: HollowSpacing.lg,
                      right: HollowSpacing.lg,
                      child: HollowIconButton(
                        icon: LucideIcons.x,
                        label: widget.closeLabel,
                        tooltip: widget.closeTooltip,
                        onPressed: widget.onClose,
                      ),
                    ),
                    if (widget.bottomBar != null)
                      Positioned(
                        left: HollowSpacing.xxl,
                        right: HollowSpacing.xxxl,
                        bottom: HollowSpacing.lg,
                        child: Align(
                          alignment: Alignment.bottomLeft,
                          child: ConstrainedBox(
                            constraints: const BoxConstraints(
                                maxWidth: kSettingsPageMaxWidth),
                            child: widget.bottomBar,
                          ),
                        ),
                      ),
                  ],
                ),
              ),
            ],
          ),
        );
      }),
    );
  }
}

/// Classic's user bar at the rail's foot. Like the channel sidebar's it runs
/// out to the server strip, through the bleed, while its content stays under
/// the rail.
class _RailUserBar extends StatelessWidget {
  final double inset;
  const _RailUserBar({required this.inset});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final hairline = BorderSide(color: hollow.border);
    return DecoratedBox(
      decoration: BoxDecoration(
        color: hollow.opaqueSurface,
        border: Border(top: hairline),
      ),
      child: DecoratedBox(
        // Over the bar, so the rail's right hairline carries on down.
        position: DecorationPosition.foreground,
        decoration: BoxDecoration(border: Border(right: hairline)),
        child: Padding(
          padding: EdgeInsets.only(left: inset),
          child: const UserBar(),
        ),
      ),
    );
  }
}

/// A settings rail: [header] above a scrolling list of groups and items.
class SettingsRail extends StatelessWidget {
  final Widget header;
  final List<Widget> children;

  const SettingsRail({super.key, required this.header, required this.children});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Container(
      width: kSettingsRailWidth,
      decoration: BoxDecoration(
        color: hollow.surface,
        border: Border(right: BorderSide(color: hollow.border)),
      ),
      child: FocusTraversalGroup(
        policy: ReadingOrderTraversalPolicy(),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            header,
            Expanded(
              child: ListView(
                padding: const EdgeInsets.fromLTRB(
                    HollowSpacing.md, 0, HollowSpacing.md, HollowSpacing.lg),
                children: children,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// The caption over a group of rail items, standing over the icons it names.
class SettingsRailGroupLabel extends StatelessWidget {
  final String label;
  const SettingsRailGroupLabel(this.label, {super.key});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Padding(
      padding: const EdgeInsets.fromLTRB(
          HollowSpacing.md, HollowSpacing.md, HollowSpacing.md, HollowSpacing.xs),
      child: Text(
        label,
        style: HollowTypography.caption.copyWith(color: hollow.textTertiary),
      ),
    );
  }
}

/// One entry in a settings rail: a grey icon and the page's name. The page on
/// screen takes a surface fill and brighter text, nothing else.
class SettingsRailItem extends StatelessWidget {
  final IconData icon;
  final String label;
  final bool selected;
  final VoidCallback onTap;

  /// Shows the notice dot after the label, read as this.
  final String? attention;

  const SettingsRailItem({
    super.key,
    required this.icon,
    required this.label,
    required this.selected,
    required this.onTap,
    this.attention,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Padding(
      padding: const EdgeInsets.only(bottom: HollowSpacing.xxs),
      child: Semantics(
        selected: selected,
        child: HollowPressable(
          onTap: onTap,
          subtle: true,
          backgroundColor: selected ? hollow.elevated : null,
          hoverColor: hollow.elevated,
          borderRadius: BorderRadius.circular(hollow.radiusMd),
          // 32 tall: the whole rail fits a 768 px laptop screen unscrolled.
          padding: const EdgeInsets.symmetric(
              horizontal: HollowSpacing.md,
              vertical: HollowSpacing.xs + HollowSpacing.xxs),
          child: Row(
            children: [
              Icon(icon, size: 16, color: hollow.textSecondary),
              const SizedBox(width: HollowSpacing.md),
              Expanded(
                child: Text(
                  label,
                  overflow: TextOverflow.ellipsis,
                  style: HollowTypography.label.copyWith(
                    color: selected ? hollow.textPrimary : hollow.textSecondary,
                  ),
                ),
              ),
              if (attention != null) ...[
                const SizedBox(width: HollowSpacing.sm),
                HollowCountBadge.dot(semanticLabel: attention),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

/// The one reminder that a place holds unsaved edits: what is pending, a ghost
/// Reset and the filled Save.
class SettingsUnsavedBar extends StatelessWidget {
  final String message;
  final String resetLabel;
  final String saveLabel;
  final bool saving;
  final VoidCallback onReset;
  final VoidCallback onSave;

  const SettingsUnsavedBar({
    super.key,
    required this.message,
    required this.onReset,
    required this.onSave,
    this.resetLabel = 'Reset',
    this.saveLabel = 'Save',
    this.saving = false,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Container(
      padding: const EdgeInsets.fromLTRB(
          HollowSpacing.lg, HollowSpacing.sm, HollowSpacing.sm, HollowSpacing.sm),
      decoration: BoxDecoration(
        color: hollow.overlay,
        borderRadius: BorderRadius.circular(hollow.radiusLg),
        border: Border.all(color: hollow.border),
        boxShadow: HollowShadows.float,
      ),
      child: Row(
        children: [
          Expanded(
            child: Text(
              message,
              style: HollowTypography.body.copyWith(color: hollow.textPrimary),
            ),
          ),
          HollowButton.ghost(
            onPressed: saving ? null : onReset,
            child: Text(resetLabel),
          ),
          const SizedBox(width: HollowSpacing.sm),
          HollowButton.filled(
            loading: saving,
            onPressed: onSave,
            child: Text(saveLabel),
          ),
        ],
      ),
    );
  }
}
