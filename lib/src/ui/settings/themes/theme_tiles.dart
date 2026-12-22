import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/theme/custom_theme.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_list_row.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/overlay_anchor.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/themes/theme_code_dialogs.dart';
import 'package:hollow/src/ui/settings/themes/theme_editor.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Every theme as a tile (Dark, Light, the built-ins, then your own), and the
/// two ways to get another one. A press puts a theme in use at once.
class ThemeTiles extends ConsumerWidget {
  const ThemeTiles({super.key});

  Future<void> _apply(
      BuildContext context, Future<void> Function() change) async {
    try {
      await change();
    } catch (e) {
      if (!context.mounted) return;
      HollowToast.show(
        context,
        friendlyError(e, fallback: "Couldn't change the theme. Try again."),
        type: HollowToastType.error,
      );
    }
  }

  /// Whether one more theme fits; says so when it does not.
  bool _hasRoom(BuildContext context, WidgetRef ref) {
    if (!ref.read(customThemesProvider.notifier).isFull) return true;
    HollowToast.show(
      context,
      'You have $kMaxSavedThemes themes. Delete one to make room.',
      type: HollowToastType.info,
    );
    return false;
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final touch = SettingsDensity.touchOf(context);
    final themes = ref.watch(customThemesProvider);
    final inUse = ref.watch(themeInUseProvider);
    final notifier = ref.read(customThemesProvider.notifier);

    final tiles = [
      for (final (mode, name, hollow) in [
        (ThemeMode.dark, 'Dark', HollowTheme.dark()),
        (ThemeMode.light, 'Light', HollowTheme.light()),
      ])
        _ThemeTile(
          name: name,
          // In use, the tile wears the accent the hue bar gives it.
          hollow: inUse.isFixed && inUse.dark == (mode == ThemeMode.dark)
              ? inUse.hollow
              : hollow,
          selected: inUse.isFixed && inUse.dark == (mode == ThemeMode.dark),
          onTap: () => _apply(context, () => notifier.useFixed(mode)),
        ),
      for (final t in kBuiltInThemes)
        _ThemeTile(
          key: ValueKey('b:${t.key}'),
          name: t.name,
          hollow: deriveTheme(t.picks).theme,
          selected: inUse.key == 'b:${t.key}',
          onTap: () => _apply(context, () => notifier.use('b:${t.key}')),
        ),
      for (final t in themes.saved)
        _ThemeTile(
          key: ValueKey(t.key),
          name: t.name,
          hollow: deriveTheme(t.picks).theme,
          selected: inUse.key == t.key,
          onTap: () => _apply(context, () => notifier.use(t.key)),
          menu: [
            HollowMenuItem(
              icon: LucideIcons.pencil,
              label: 'Edit',
              onTap: () => openThemeEditor(context, saved: t),
            ),
            HollowMenuItem(
              icon: LucideIcons.share2,
              label: 'Share',
              onTap: () => showShareTheme(context, t.name, t.picks),
            ),
            HollowMenuItem(
              icon: LucideIcons.copy,
              label: 'Duplicate',
              onTap: () {
                if (!_hasRoom(context, ref)) return;
                _apply(context, () => notifier.duplicate(t));
              },
            ),
            const HollowMenuDivider(),
            HollowMenuItem(
              icon: LucideIcons.trash2,
              label: 'Delete',
              isDanger: true,
              onTap: () => _delete(context, ref, t),
            ),
          ],
        ),
    ];

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        const SizedBox(height: HollowSpacing.sm),
        _TileGrid(tiles: tiles),
        const SizedBox(height: HollowSpacing.xs),
        // The labels start on the tiles' edge, the hover runs past it.
        HollowBleed(
          horizontal: HollowSpacing.md,
          child: HollowButtonTouchScope(
            touch: touch,
            child: Wrap(
              spacing: HollowSpacing.sm,
              children: [
                HollowButton.ghost(
                  compact: true,
                  onPressed: () {
                    if (_hasRoom(context, ref)) openThemeEditor(context);
                  },
                  child: const Text('New theme'),
                ),
                HollowButton.ghost(
                  compact: true,
                  onPressed: () {
                    if (_hasRoom(context, ref)) showAddTheme(context);
                  },
                  child: const Text('Add from a code'),
                ),
              ],
            ),
          ),
        ),
        const SizedBox(height: HollowSpacing.sm),
      ],
    );
  }

  Future<void> _delete(
      BuildContext context, WidgetRef ref, SavedTheme theme) async {
    final notifier = ref.read(customThemesProvider.notifier);
    final inUse = ref.read(themeInUseProvider);
    await showHollowConfirm(
      context: context,
      title: 'Delete ${theme.name}?',
      message: inUse.key == theme.key
          ? "It's the theme you're using, so Hollow goes back to "
              "${inUse.dark ? 'Dark' : 'Light'}. This can't be undone."
          : "This can't be undone.",
      confirmLabel: 'Delete',
      destructive: true,
      onConfirm: () => notifier.delete(theme.id),
    );
  }
}

/// Equal columns, as many as fit: five on a settings page, three on a phone.
class _TileGrid extends StatelessWidget {
  final List<Widget> tiles;

  const _TileGrid({required this.tiles});

  static const _gap = HollowSpacing.md;

  @override
  Widget build(BuildContext context) {
    final touch = SettingsDensity.touchOf(context);
    // Names grow with the text, so their columns do too.
    final growth = MediaQuery.textScalerOf(context).scale(12) / 12;
    return LayoutBuilder(builder: (context, constraints) {
      final width = constraints.maxWidth;
      final fit = (width + _gap) ~/ (112 * growth.clamp(1.0, 1.6) + _gap);
      final columns = fit.clamp(width < 480 && growth < 1.4 ? 3 : 2, 5);
      final tile = (width - _gap * (columns - 1)) / columns;
      return Wrap(
        spacing: _gap,
        runSpacing: touch ? HollowSpacing.xs : HollowSpacing.sm,
        children: [
          for (final t in tiles)
            // Floored, or five rounded-up tiles overflow into four.
            SizedBox(width: tile.floorToDouble(), child: t),
        ],
      );
    });
  }
}

class _ThemeTile extends StatelessWidget {
  final String name;
  final HollowTheme hollow;
  final bool selected;
  final VoidCallback onTap;

  /// A theme of the person's own has one, behind "···" and a right click.
  final List<HollowMenuEntry>? menu;

  const _ThemeTile({
    super.key,
    required this.name,
    required this.hollow,
    required this.selected,
    required this.onTap,
    this.menu,
  });

  void _openMenu(BuildContext context, Offset anchor, {bool alignEnd = false}) {
    final menu = this.menu;
    if (menu == null) return;
    showHollowMenu(
      context: context,
      anchor: anchor,
      alignEnd: alignEnd,
      builder: (_, _) => menu,
    );
  }

  @override
  Widget build(BuildContext context) {
    final app = HollowTheme.of(context);
    final touch = SettingsDensity.touchOf(context);
    // The name's band holds the menu button's whole hit area and doubles as
    // the gaps around the name.
    final band = touch ? 44.0 : 28.0;
    final menuButton = menu == null
        ? null
        : Builder(
            builder: (context) => HollowIconButton(
              icon: LucideIcons.ellipsis,
              label: 'Options for $name',
              tooltip: 'Options',
              size: touch ? 44 : 24,
              onPressed: () {
                final box = context.findRenderObject() as RenderBox?;
                _openMenu(
                  context,
                  overlayAnchorOf(context,
                      localOffset: Offset(
                          box?.size.width ?? 0, box?.size.height ?? 0)),
                  alignEnd: true,
                );
              },
            ),
          );

    final tile = Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        MergeSemantics(
          child: Semantics(
            selected: selected,
            child: HollowPressable(
              onTap: onTap,
              subtle: true,
              semanticLabel: '$name theme',
              borderRadius: BorderRadius.circular(app.radiusMd),
              child: _TileArt(
                hollow: hollow,
                selected: selected,
                height: touch ? 72 : 76,
              ),
            ),
          ),
        ),
        ConstrainedBox(
          constraints: BoxConstraints(minHeight: band),
          child: Stack(
            alignment: AlignmentDirectional.centerStart,
            children: [
              ExcludeSemantics(
                child: Padding(
                  padding: EdgeInsetsDirectional.only(
                      end: menu == null
                          ? 0
                          : touch
                              ? HollowSpacing.xl + HollowSpacing.xs
                              : HollowSpacing.xl),
                  child: Text(
                    name,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: HollowTypography.label.copyWith(
                      color: selected ? app.textPrimary : app.textSecondary,
                    ),
                  ),
                ),
              ),
              if (menuButton != null)
                // On touch the glyph sits near the tile's edge, not inset by
                // the unseen half of its target.
                PositionedDirectional(
                  end: touch ? -HollowSpacing.md : -HollowSpacing.xs,
                  child: menuButton,
                ),
            ],
          ),
        ),
      ],
    );
    return ContextMenuTarget(
      enabled: menu != null,
      longPressOnTouch: true,
      semanticLabel: 'Options for $name',
      onOpen: (anchor) => _openMenu(context, anchor),
      child: tile,
    );
  }
}

/// A theme as a picture: its panels and canvas, text on both, one button.
class _TileArt extends StatelessWidget {
  final HollowTheme hollow;
  final bool selected;
  final double height;

  const _TileArt({
    required this.hollow,
    required this.selected,
    required this.height,
  });

  static const _ring = 2.0;

  @override
  Widget build(BuildContext context) {
    final app = HollowTheme.of(context);
    return SizedBox(
      height: height,
      child: Stack(
        clipBehavior: Clip.none,
        children: [
          Positioned.fill(
            child: Container(
              clipBehavior: Clip.antiAlias,
              decoration: BoxDecoration(
                color: hollow.background,
                borderRadius: BorderRadius.circular(app.radiusMd),
              ),
              foregroundDecoration: BoxDecoration(
                border: Border.all(color: app.border),
                borderRadius: BorderRadius.circular(app.radiusMd),
              ),
              child: CustomPaint(painter: _ArtPainter(hollow)),
            ),
          ),
          if (selected)
            Positioned(
              left: -_ring * 2,
              top: -_ring * 2,
              right: -_ring * 2,
              bottom: -_ring * 2,
              child: DecoratedBox(
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(app.radiusLg),
                  border: Border.all(color: app.accentText, width: _ring),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

class _ArtPainter extends CustomPainter {
  final HollowTheme hollow;

  const _ArtPainter(this.hollow);

  @override
  void paint(Canvas canvas, Size size) {
    void bar(double left, double top, double width, double height, Color color,
            [double radius = 99]) =>
        canvas.drawRRect(
          RRect.fromRectAndRadius(
            Rect.fromLTWH(size.width * left, top, size.width * width, height),
            Radius.circular(radius),
          ),
          Paint()..color = color,
        );
    canvas.drawRect(Rect.fromLTWH(0, 0, size.width * 0.32, size.height),
        Paint()..color = hollow.surface);
    bar(0.07, 14, 0.18, 5, hollow.textSecondary);
    bar(0.07, 26, 0.13, 5, hollow.textSecondary);
    bar(0.41, 14, 0.26, 5, hollow.textPrimary);
    bar(0.41, 26, 0.44, 5, hollow.textSecondary);
    bar(0.66, size.height - 24, 0.26, 14, hollow.accent, hollow.radiusXs);
  }

  @override
  bool shouldRepaint(_ArtPainter old) => old.hollow != hollow;
}
