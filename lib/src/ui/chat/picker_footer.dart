import 'package:flutter/widgets.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../../theme/hollow_spacing.dart';
import '../components/hollow_button.dart';
import '../components/hollow_chip.dart';
import '../components/hollow_icon_button.dart';

/// One quiet icon action in a picker footer.
class PickerFooterAction {
  final IconData icon;

  /// Tooltip and screen-reader name.
  final String label;
  final VoidCallback onPressed;

  const PickerFooterAction(
      {required this.icon, required this.label, required this.onPressed});
}

/// A picker's footer: the one action for the open collection (upload into
/// it), then its quiet icon actions. All ghost: a toolbar never mixes variants.
class PickerFooter extends StatelessWidget {
  final String label;
  final String? semanticLabel;
  final VoidCallback? onPressed;
  final bool busy;
  final List<PickerFooterAction> actions;

  const PickerFooter({
    super.key,
    required this.label,
    required this.onPressed,
    this.semanticLabel,
    this.busy = false,
    this.actions = const [],
  });

  @override
  Widget build(BuildContext context) {
    final touch = HollowChip.onTouchPlatform;
    return Padding(
      padding: const EdgeInsets.all(HollowSpacing.sm),
      child: Row(
        children: [
          Expanded(
            child: HollowButton.ghost(
              icon: const Icon(LucideIcons.imagePlus, size: 14),
              onPressed: onPressed,
              loading: busy,
              compact: !touch,
              touch: touch,
              expand: true,
              semanticLabel: semanticLabel ?? label,
              // Flexible: the button lays its child in a min-size Row, so a
              // bare Text overflows however narrow the button gets.
              child: Flexible(
                child:
                    Text(label, maxLines: 1, overflow: TextOverflow.ellipsis),
              ),
            ),
          ),
          for (final (i, action) in actions.indexed) ...[
            SizedBox(width: i == 0 ? HollowSpacing.sm : HollowSpacing.xs),
            HollowIconButton(
              icon: action.icon,
              label: action.label,
              size: touch ? 44 : 32,
              onPressed: action.onPressed,
            ),
          ],
        ],
      ),
    );
  }
}

/// The Manage button every picker footer ends with.
PickerFooterAction pickerManageAction(String label, VoidCallback onPressed) =>
    PickerFooterAction(
        icon: LucideIcons.slidersHorizontal, label: label, onPressed: onPressed);
