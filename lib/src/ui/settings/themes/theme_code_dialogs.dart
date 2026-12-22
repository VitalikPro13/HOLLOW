import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/core/theme_code.dart';
import 'package:hollow/src/theme/custom_theme.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_copy_field.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/settings/settings_shared.dart';
import 'package:hollow/src/ui/settings/themes/theme_sample.dart';

/// The line that carries a theme to somebody else, to copy.
Future<void> showShareTheme(
        BuildContext context, String name, ThemePicks picks) =>
    showHollowDialog<void>(
      context: context,
      builder: (_) => HollowDialog(
        title: 'Share ${cleanThemeName(name)}',
        width: 420,
        showClose: true,
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            const HollowDialogText('Anyone with this code can add your theme.'),
            const SizedBox(height: HollowSpacing.lg),
            HollowCopyField(
                value: themeShareLine(name, picks), name: 'Theme code'),
          ],
        ),
      ),
    );

/// Adds a theme from a line somebody shared, shown before it is kept.
Future<void> showAddTheme(BuildContext context) => showHollowDialog<void>(
      context: context,
      builder: (_) => const AddThemeDialog(),
    );

class AddThemeDialog extends ConsumerStatefulWidget {
  const AddThemeDialog({super.key});

  @override
  ConsumerState<AddThemeDialog> createState() => _AddThemeDialogState();
}

class _AddThemeDialogState extends ConsumerState<AddThemeDialog>
    with HollowDialogAction {
  final _code = TextEditingController();
  final _name = TextEditingController();
  ThemeCodeResult _result = parseThemeCode('');

  /// The name follows the code until the person types one.
  bool _nameTyped = false;

  @override
  void dispose() {
    _code.dispose();
    _name.dispose();
    super.dispose();
  }

  void _onCode(String text) {
    setState(() => _result = parseThemeCode(text));
    if (_result.picks != null && !_nameTyped) {
      _name.text = _result.name.isEmpty ? kDefaultThemeName : _result.name;
    }
  }

  String? get _error => switch (_result.problem) {
        null || ThemeCodeProblem.empty => null,
        ThemeCodeProblem.none => "That isn't a theme code. It starts with HT1.",
        ThemeCodeProblem.several => 'Paste one theme code at a time.',
        ThemeCodeProblem.newer => 'This theme needs a newer Hollow.',
      };

  Future<void> _add() async {
    final picks = _result.picks;
    if (picks == null) return;
    final done = await runDialogAction(
      () => ref.read(customThemesProvider.notifier).add(_name.text, picks),
      fallback: "Couldn't save the theme. Try again.",
    );
    if (done && mounted) Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final picks = _result.picks;
    return HollowDialog(
      title: 'Add a theme',
      width: 420,
      busy: actionRunning,
      error: actionError,
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          const SettingsFieldLabel(label: 'Theme code'),
          const SizedBox(height: HollowSpacing.xs),
          HollowTextField(
            controller: _code,
            autofocus: true,
            hintText: 'Paste a code here',
            minLines: 1,
            // A copied message may span lines; one line would glue the name
            // of a line above to the code.
            maxLines: 3,
            textInputAction: TextInputAction.done,
            style: HollowTypography.mono.copyWith(color: hollow.textPrimary),
            maxLength: kMaxThemeCodeInput,
            showCounter: false,
            inputFormatters: [
              LengthLimitingTextInputFormatter(kMaxThemeCodeInput),
            ],
            errorText: _error,
            onChanged: _onCode,
          ),
          if (picks != null) ...[
            const SizedBox(height: HollowSpacing.lg),
            ThemeSample(theme: deriveTheme(picks), height: 210, full: false),
            const SizedBox(height: HollowSpacing.lg),
            const SettingsFieldLabel(label: 'Name'),
            const SizedBox(height: HollowSpacing.xs),
            HollowTextField(
              controller: _name,
              hintText: kDefaultThemeName,
              maxLength: kMaxThemeNameLength,
              showCounter: false,
              onChanged: (_) => _nameTyped = true,
              onSubmitted: (_) => _add(),
            ),
          ],
        ],
      ),
      actions: [
        HollowButton.ghost(
          onPressed: actionRunning ? null : () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        HollowButton.filled(
          onPressed: picks == null ? null : _add,
          loading: actionRunning,
          child: const Text('Add theme'),
        ),
      ],
    );
  }
}
