import 'package:flutter/material.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/theme/custom_theme.dart';
import 'package:hollow/src/theme/hollow_shadows.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_card.dart';
import 'package:hollow/src/ui/components/hollow_count_badge.dart';
import 'package:hollow/src/ui/components/hollow_divider.dart';

/// A small Hollow drawn in [theme]: channels, two messages, a menu and the
/// composer, so every surface and text tier a pick changes is on it. A
/// picture: nothing on it can be pressed or focused.
class ThemeSample extends StatelessWidget {
  final DerivedTheme theme;
  final double height;

  /// The open menu and the link card; left out where the sample is small.
  final bool full;

  const ThemeSample({
    super.key,
    required this.theme,
    required this.height,
    this.full = true,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = theme.theme;
    return Semantics(
      label: 'Sample of the theme',
      image: true,
      child: ExcludeSemantics(
        child: ExcludeFocus(
          child: IgnorePointer(
            // A picture of the app, so it keeps its size when text grows.
            child: MediaQuery.withNoTextScaling(
              child: Theme(
                data: HollowThemeData.of(hollow,
                    theme.dark ? Brightness.dark : Brightness.light),
                child: Container(
                  height: height,
                  clipBehavior: Clip.antiAlias,
                  foregroundDecoration: BoxDecoration(
                    border: Border.all(color: hollow.border),
                    borderRadius: BorderRadius.circular(hollow.radiusMd),
                  ),
                  decoration: BoxDecoration(
                    color: hollow.background,
                    borderRadius: BorderRadius.circular(hollow.radiusMd),
                  ),
                  child: Row(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      const SizedBox(width: _sideWidth, child: _Side()),
                      const HollowVerticalDivider(),
                      Expanded(child: _Chat(full: full)),
                    ],
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

const double _sideWidth = 112;

class _Side extends StatelessWidget {
  const _Side();

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    Widget row(String name, {bool selected = false, int unread = 0}) =>
        Container(
          padding: const EdgeInsets.all(HollowSpacing.sm),
          decoration: BoxDecoration(
            color: selected ? hollow.accentMuted : null,
            borderRadius: BorderRadius.circular(hollow.radiusMd),
          ),
          child: Row(
            children: [
              Expanded(
                child: Text(
                  name,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: HollowTypography.label.copyWith(
                    color:
                        selected ? hollow.accentText : hollow.textSecondary,
                  ),
                ),
              ),
              if (unread > 0) HollowCountBadge(count: unread),
            ],
          ),
        );
    return ColoredBox(
      color: hollow.surface,
      child: ListView(
        physics: const NeverScrollableScrollPhysics(),
        padding: const EdgeInsets.all(HollowSpacing.sm),
        children: [
          row('general', selected: true),
          row('photos', unread: 3),
          row('trips'),
        ],
      ),
    );
  }
}

class _Chat extends StatelessWidget {
  final bool full;

  const _Chat({required this.full});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final body = HollowTypography.body.copyWith(color: hollow.textPrimary);
    // The small sample has room for one line each; a wrapped one is cut in two.
    final lines = full ? null : 1;
    final overflow = full ? null : TextOverflow.ellipsis;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Container(
          color: hollow.surface,
          padding: const EdgeInsets.symmetric(
              horizontal: HollowSpacing.md, vertical: HollowSpacing.sm),
          child: Text(
            'general',
            style: HollowTypography.label.copyWith(
                color: hollow.textPrimary, fontWeight: FontWeight.w600),
          ),
        ),
        const HollowDivider(),
        Expanded(
          child: Stack(
            children: [
              // Clipped, never squeezed: a short sample shows the first lines.
              Positioned.fill(
                child: SingleChildScrollView(
                  physics: const NeverScrollableScrollPhysics(),
                  padding: const EdgeInsets.symmetric(
                      vertical: HollowSpacing.sm),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      _Message(
                        name: 'Marek',
                        nameColor: hollow.accentText,
                        time: '14:02',
                        child: Text('Did the ferry times change?',
                            maxLines: lines, overflow: overflow, style: body),
                      ),
                      _Message(
                        name: 'Ania',
                        nameColor: hollow.textPrimary,
                        time: '14:03',
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            Text.rich(
                              TextSpan(text: 'Yes, see ', children: [
                                TextSpan(
                                  text: 'the new page',
                                  style: body.copyWith(
                                      color: hollow.accentText),
                                ),
                              ]),
                              maxLines: lines,
                              overflow: overflow,
                              style: body,
                            ),
                            if (full) ...[
                              const SizedBox(height: HollowSpacing.sm),
                              const _LinkCard(),
                            ],
                          ],
                        ),
                      ),
                    ],
                  ),
                ),
              ),
              if (full)
                const Positioned(
                  right: HollowSpacing.md,
                  bottom: HollowSpacing.sm,
                  child: _Menu(),
                ),
            ],
          ),
        ),
        const Padding(
          padding: EdgeInsets.fromLTRB(
              HollowSpacing.md, 0, HollowSpacing.md, HollowSpacing.md),
          child: _Composer(),
        ),
      ],
    );
  }
}

class _Message extends StatelessWidget {
  final String name;
  final Color nameColor;
  final String time;
  final Widget child;

  const _Message({
    required this.name,
    required this.nameColor,
    required this.time,
    required this.child,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Padding(
      padding: const EdgeInsets.symmetric(
          horizontal: HollowSpacing.md, vertical: HollowSpacing.xs),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          CircleAvatar(
            radius: 14,
            backgroundColor: colorFromId(name),
            child: Text(
              name[0],
              style: HollowTypography.label.copyWith(
                color: Colors.white, // design-ignore: initials on an identity colour, as HollowAvatar
              ),
            ),
          ),
          const SizedBox(width: HollowSpacing.sm),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  children: [
                    Flexible(
                      child: Text(
                        name,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: HollowTypography.label.copyWith(
                            color: nameColor, fontWeight: FontWeight.w600),
                      ),
                    ),
                    const SizedBox(width: HollowSpacing.sm),
                    Text(
                      time,
                      style: HollowTypography.caption
                          .copyWith(color: hollow.textTertiary),
                    ),
                  ],
                ),
                child,
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class _LinkCard extends StatelessWidget {
  const _LinkCard();

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return HollowCard(
      padding: const EdgeInsets.all(HollowSpacing.sm),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text('Summer timetable',
              style:
                  HollowTypography.label.copyWith(color: hollow.textPrimary)),
          Text('First boat leaves at 6:40',
              style: HollowTypography.bodySmall
                  .copyWith(color: hollow.textSecondary)),
        ],
      ),
    );
  }
}

class _Menu extends StatelessWidget {
  const _Menu();

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    Widget row(String label, {Color? color, bool hovered = false}) => Container(
          padding: const EdgeInsets.symmetric(
              horizontal: HollowSpacing.sm, vertical: HollowSpacing.xs),
          decoration: BoxDecoration(
            color: hovered ? hollow.hover : null,
            borderRadius: BorderRadius.circular(hollow.radiusXs),
          ),
          child: Text(label,
              style: HollowTypography.label
                  .copyWith(color: color ?? hollow.textPrimary)),
        );
    return Container(
      width: 132,
      padding: const EdgeInsets.all(HollowSpacing.xs),
      decoration: BoxDecoration(
        color: hollow.overlay,
        borderRadius: BorderRadius.circular(hollow.radiusMd),
        border: Border.all(color: hollow.border),
        boxShadow: HollowShadows.float,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          row('Reply', hovered: true),
          row('Copy text'),
          row('Delete', color: hollow.error),
        ],
      ),
    );
  }
}

class _Composer extends StatelessWidget {
  const _Composer();

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Container(
      padding: const EdgeInsets.only(
        left: HollowSpacing.md,
        top: HollowSpacing.xs,
        right: HollowSpacing.xs,
        bottom: HollowSpacing.xs,
      ),
      decoration: BoxDecoration(
        color: hollow.elevated,
        borderRadius: BorderRadius.circular(hollow.radiusMd),
        border: Border.all(color: hollow.border),
      ),
      child: Row(
        children: [
          Expanded(
            child: Text(
              'Message general',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style:
                  HollowTypography.body.copyWith(color: hollow.textTertiary),
            ),
          ),
          HollowButton.filled(
            compact: true,
            onPressed: () {},
            child: const Text('Send'),
          ),
        ],
      ),
    );
  }
}
